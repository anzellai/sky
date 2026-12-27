//! Acceptance test for `sky spa-split` (Phase B3/B4 of the Sky.Spa auto-split).
//!
//! Runs the source-to-source GENERATOR on the crafted skeleton fixture under
//! `tests/fixtures/spa-split` (Model {n,log}; Msg Bump|Persist; server helper
//! `saveN` with a File effect; `Bump` pure, `Persist` inline File effect →
//! read-set {n}, write-set {log}) and asserts:
//!
//!   1. The generator emits the three-tree split (shared / backend / frontend).
//!   2. SECURITY: no server-tainted value/function (`saveN`, `File.`, `Db.`,
//!      `System.`) leaks into the frontend source.
//!   3. Both projects BUILD — the backend natively and the frontend to wasm
//!      (`--target web`). Gated on the Go toolchain via `live_gate`.
//!
//! The build legs need Go + the wasm target, so they gate through `live_gate`;
//! the generation + leak-check legs need only the in-repo stdlib and always run.

use std::path::PathBuf;
use std::process::Command;

#[path = "../src/live_gate.rs"]
mod live_gate;
use live_gate::{required, Need};

// Every server this file starts is held by a `ChildGroup`: it and everything
// it starts end with the test, on a panic too.
#[cfg(unix)]
#[path = "support/child_group.rs"]
mod child_group;
#[cfg(unix)]
use child_group::ChildGroup;

// A Sky.Spa client that sends what a real page sends: the cookie, the page
// token, the tags and the wire hash (docs/skyspa/auto-split.md §30).
#[path = "support/spa_client.rs"]
mod spa_client;
use spa_client::SpaTab;

const SKY: &str = env!("CARGO_BIN_EXE_sky");

// Each test in this file generates + `go build`s two projects (backend native +
// frontend wasm). Cargo runs the tests in a binary in parallel by default, so
// three of them at once means up to six concurrent `go build`s — which contend
// and time out under load, an intermittent false red (same class as the
// db_cluster flake). Serialize the build-heavy bodies through one lock: the
// generation + assertions are cheap, but only one test compiles at a time.
static BUILD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn have_go() -> bool {
    Command::new("go")
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-split/src/Main.sky")
}

fn todos_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-split-todos/src/Main.sky")
}

fn push_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-push-counter/src/Main.sky")
}

fn multimodule_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-split-multimodule/src/Main.sky")
}

fn mixed_codec_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-mixed-codec/src/Main.sky")
}

fn error_wire_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-error-wire/src/Main.sky")
}

fn ai_failure_wire_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-ai-failure-wire/src/Main.sky")
}

fn msg_with_wire_types_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-msg-with-wire-types/src/Main.sky")
}

fn union_wire_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-union-wire/src/Main.sky")
}

fn auto_record_codec_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-auto-record-codec/src/Main.sky")
}

fn wire_type_names_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-wire-type-names/src/Main.sky")
}

fn bare_adt_wire_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-bare-adt-wire/src/Main.sky")
}

fn ssr_multimodule_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-multimodule")
}

fn clientonly_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-split-clientonly/src/Main.sky")
}

fn clientnative_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-split-clientnative/src/Main.sky")
}

fn explicit_rpc_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-split-explicit-rpc/src/Main.sky")
}

fn server_chain_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-server-chain/src/Main.sky")
}

fn guard_wrapper_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-guard-wrapper/src/Main.sky")
}

fn client_result_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-client-result/src/Main.sky")
}

fn guarded_chain_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-guarded-chain/src/Main.sky")
}

fn multihop_chain_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-multihop-chain/src/Main.sky")
}

fn derived_read_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-derived-read/src/Main.sky")
}

/// The wasm bundle is content-hashed (main.<hash>.wasm), so check for that shape
/// rather than a fixed `main.wasm`.
fn dist_has_wasm(dist: &std::path::Path) -> bool {
    std::fs::read_dir(dist)
        .map(|rd| {
            rd.filter_map(|e| e.ok()).any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("main.") && n.ends_with(".wasm")
            })
        })
        .unwrap_or(false)
}

/// A fresh directory per call. The tests of this file run in parallel in one
/// process, and two calls in the same clock tick got the same name: one test
/// then read the sources another had written. A counter keeps every name
/// distinct.
fn scratch() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let uniq = format!(
        "sky-spasplit-{}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    std::env::temp_dir().join(uniq)
}

/// Recursively copy `src` → `dst`, skipping generated build dirs (so a committed
/// fixture's stray local `.skyapp`/`sky-out`/`dist` never rides along). Used by
/// the `--target web:app` tests, which build INTO the project dir and so must
/// run on a scratch copy, never the checked-in tree.
fn copy_tree(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let n = name.to_string_lossy();
        if matches!(
            n.as_ref(),
            ".skyapp" | ".split" | "sky-out" | "sky-out-rust" | ".skycache" | ".skydeps" | "dist"
        ) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

fn web_config_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/std-app-web-config")
}

/// Write a minimal `sky.toml` + a Std.App `App.app` `src/Main.sky` from `main_sky`
/// into a fresh scratch project dir. Used by the BUG-2/BUG-3 `--target web:app`
/// synthesis tests, which need a specific `App.app` shape rather than a committed
/// fixture.
fn scratch_std_app(name: &str, main_sky: &str) -> PathBuf {
    let dir = scratch();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        format!("name = \"{name}\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n"),
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), main_sky).unwrap();
    dir
}

#[test]
fn generates_a_buildable_split_with_no_server_leak_into_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    // 1. Generate.
    let status = Command::new(SKY)
        .args([
            "spa-split",
            fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    // The three-tree split exists.
    for rel in [
        "shared/Shared.sky",
        "backend/src/Main.sky",
        "backend/src/Shared.sky",
        "backend/sky.toml",
        "frontend/src/Main.sky",
        "frontend/src/Shared.sky",
        "frontend/sky.toml",
    ] {
        assert!(out.join(rel).is_file(), "generator must write {rel}");
    }

    // 2. SECURITY — the frontend source must not contain any server-tainted
    // value or effect kernel. This is the spine of the split.
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let front_shared = std::fs::read_to_string(out.join("frontend/src/Shared.sky")).unwrap();
    for needle in ["File.", "saveN", "Db.", "System."] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`"
        );
        assert!(
            !front_shared.contains(needle),
            "SECURITY LEAK: frontend/src/Shared.sky contains `{needle}`"
        );
    }
    // The backend, by contrast, MUST carry the effect (it runs it server-side).
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("saveN"),
        "backend must keep the server effect saveN"
    );
    assert!(
        back.contains("SpaServer_.rpc \"POST /_rpc/Persist\""),
        "backend must expose the generated RPC endpoint"
    );
    // The frontend must reach the effect through the typed RPC boundary instead.
    assert!(
        front.contains("SpaLib_.rpc") && front.contains("/_rpc/Persist"),
        "frontend must call the RPC boundary for the server branch"
    );

    // 3. Both projects build (Go-gated). Backend native, frontend wasm.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(backend_build.success(), "backend must build natively");
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend build must produce sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(frontend_build.success(), "frontend must build to wasm");
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend build must stage a content-hashed main.<hash>.wasm"
    );
    assert!(
        out.join("frontend/dist/index.html").is_file(),
        "frontend build must stage dist/index.html"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Where the backend runs `update` on the Msg `app` (constructor `ctor`) with the
/// model `model`. A server arm whose effect set holds a guarded family passes its
/// Msg through the forge arm marker first (`update (spaForgeArm_ "<ctor>"
/// "<families>" (<app>)) <model>`, ea46f49d7); any other arm calls `update
/// (<app>) <model>`. Both forms rebuild the same Msg from the same wire fields.
fn find_backend_update(back: &str, ctor: &str, app: &str, model: &str) -> Option<usize> {
    if let Some(i) = back.find(&format!("update ({app}) {model}")) {
        return Some(i);
    }
    let head = format!("update (spaForgeArm_ \"{ctor}\" \"");
    let tail = format!("\" ({app})) {model}");
    let mut from = 0;
    while let Some(rel) = back[from..].find(&head) {
        let at = from + rel;
        let rest = &back[at + head.len()..];
        if let Some(q) = rest.find('"') {
            let families = &rest[..q];
            if !families.contains('\n') && rest[q..].starts_with(&tail) {
                return Some(at);
            }
        }
        from = at + head.len();
    }
    None
}

/// Read-set completeness for a model-DERIVED value threaded into a helper.
///
/// The field lines of the generated wire record `name` in `shared`, following a
/// one-line alias to the record that owns the shape (`type alias BReq =\n
/// AReq`) and expanding an embedded whole model (`spaWholeModel_ :
/// SpaModelWire_`) into the Model fields it carries.
fn wire_record_fields(shared: &str, name: &str) -> String {
    let start = shared
        .find(&format!("type alias {name} =\n"))
        .unwrap_or_else(|| panic!("type alias {name} missing:\n{shared}"));
    let block = &shared[start..];
    let end = block.find("\n\n").unwrap_or(block.len());
    let block = &block[..end];
    let body = block.lines().skip(1).collect::<Vec<_>>().join("\n");
    let trimmed = body.trim();
    if !trimmed.starts_with('{') {
        return wire_record_fields(shared, trimmed);
    }
    let mut out = String::new();
    for line in body.lines() {
        let field = line.trim().trim_start_matches(['{', ',']).trim();
        if let Some(model_ty) = field.strip_prefix("spaWholeModel_ : ") {
            out.push_str(&wire_record_fields(shared, model_ty.trim()));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Regression for a silent-wrong-answer bug found in shop-app prod: a SERVER
/// branch `SetRegion` computed shipping through
/// `recomputeTotals (clear { model | region = r })`, where `recomputeTotals` reads
/// `model.basket`. That read of `basket` is reachable ONLY through the helper
/// chain (never a direct `model.basket` in the branch), and the read-set analysis
/// DROPPED it — so the generated RPC request carried only the Msg arg, the server
/// rebuilt the model from a fresh `init ()` (empty basket), and shipping came back
/// `0` for every region (`shippingForBasket []` is 0). No panic, just a wrong
/// value — the class Sky must never produce.
///
/// The fixture mirrors it minimally: `SetScale k` runs
/// `recompute (clear { model | scale = k })`, and `recompute` reads `m.n` while
/// doing a pure-typed server read (`System.getenvOr`). The fix
/// (`spa_partition::collect_reads`, the `model_write_shape` arm) over-approximates
/// the read-set to the WHOLE model whenever a model-derived value flows into a
/// callee, so `SetScaleReq` carries every model field — `n` included — and the
/// handler reconstructs the client's real model instead of `init ()`.
#[test]
fn derived_model_threaded_into_helper_keeps_the_read_in_the_request() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            derived_read_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    // Three branches read `n` ONLY through a helper, via three different shapes the
    // read-set analysis must all fail CLOSED on (send the whole model):
    //   * SetScale    — model-derived value passed DIRECTLY to the reading helper
    //   * SetScaleLet — the model-derived value is `let`-bound first (alias)
    //   * SetScaleVia — the model flows through a 2-arg helper (`stamp k model`)
    // For each, the generated `<Msg>Req` must carry the whole model (n/scale/log),
    // or the server reruns the branch against a fresh `init ()` → wrong answer.
    for req in ["SetScaleReq", "SetScaleLetReq", "SetScaleViaReq"] {
        assert!(
            shared.contains(&format!("type alias {req}")),
            "{req} must exist (branch must be a SERVER RPC):\n{shared}"
        );
        let block = wire_record_fields(&shared, req);
        for field in ["n :", "scale :", "log :"] {
            assert!(
                block.contains(field),
                "{req} must carry `{field}` (whole-model read-set — the helper-threaded \
                 read of `n` must not be dropped):\n{block}"
            );
        }
    }

    // And the backend handler must reconstruct the model from the wire payload
    // (the embedded whole model, `m = p.spaWholeModel_`), NOT from a fresh
    // `init ()`, so the branch runs against the client's real state.
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    let hstart = back
        .find("setScaleHandler")
        .expect("setScaleHandler present");
    let hblock = &back[hstart..];
    let hend = hblock.find("Task.succeed").unwrap_or(hblock.len());
    let hblock = &hblock[..hend];
    assert!(
        hblock.contains("m =\n                    p.spaWholeModel_"),
        "setScaleHandler must rebuild the model from the payload (p.spaWholeModel_), \
         not init ():\n{hblock}"
    );

    // Msg-arg / Model-field NAME COLLISION: `SetScaleArg scale` binds an arg named
    // `scale`, which the Model also has. Under the whole-model request the arg must
    // ride a RENAMED field (`spaMsgArg_scale`) so the handler uses the NEW value,
    // not the old model field. (The shop-app `SetRegion` "switching location
    // does nothing" bug: the arg was dropped as a duplicate.)
    assert!(
        shared.contains("spaMsgArg_scale"),
        "SetScaleArgReq must carry the collision-renamed Msg arg `spaMsgArg_scale` \
         alongside the model's `scale` field:\n{shared}"
    );
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    assert!(
        front.contains("spaMsgArg_scale = scale"),
        "the dispatch must send the NEW arg value under the renamed field \
         (spaMsgArg_scale = scale):\n(SetScaleArg dispatch missing)"
    );
    assert!(
        find_backend_update(&back, "SetScaleArg", "SetScaleArg p.spaMsgArg_scale", "m").is_some(),
        "the handler must construct the Msg from the renamed arg field \
         (update (SetScaleArg p.spaMsgArg_scale)), not p.scale (the old model \
         field):\n(SetScaleArg handler wrong)"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// A client-ONLY app (every `update` branch pure, no effect kernels) still
/// spa-splits into a buildable backend. Regression for the empty-route-list bug:
/// with no RPC/push routes the generated `Server.listen` list opened
/// `[ , Server.static …]` — a leading comma the parser rejected — so `sky build`
/// on the generated backend failed with a PARSE ERROR. The static-asset route is
/// now a normal list entry, so the `[` always has a first element to attach to.
#[test]
fn client_only_app_generates_a_buildable_static_only_backend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            clientonly_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on a client-only app"
    );

    // The backend has NO RPC routes (nothing was server-tainted) but MUST still
    // serve static assets — and the generated list must be well-formed.
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("SpaServer_.static \"/\" \"../frontend/dist\""),
        "backend must still serve the frontend's static assets"
    );
    assert!(
        !back.contains("/_rpc/"),
        "a client-only app must generate no RPC endpoints"
    );
    // The exact defect: a list opening with a leading comma.
    assert!(
        !back.contains("[\n        , SpaServer_.static") && !back.contains("[ , SpaServer_.static"),
        "backend Server.listen list must not open with a leading comma"
    );

    // The real proof: the generated backend BUILDS (it used to fail to parse).
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "client-only backend must build (regression: leading-comma parse error)"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend build must produce sky-out/app"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// `App.withClientCrypto` on a Std.App entry, built for `--target web:app`: the
/// synthesis carries it to `Spa.withClientCrypto`, the key operations stay in the
/// wasm client (no RPC), the SSR first paint and the saved model write the
/// device's `Maybe Noise.Handshake` field as `Nothing`, and the backend and the
/// wasm frontend both build.
#[test]
fn client_crypto_std_app_builds_and_leaves_keys_out_of_the_first_paint() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/std-app-client-crypto");
    let dir = scratch();
    let _ = std::fs::remove_dir_all(&dir);
    let cp = Command::new("cp")
        .arg("-R")
        .arg(&src)
        .arg(&dir)
        .status()
        .expect("cp -R fixture");
    assert!(cp.success());
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&dir)
        .output()
        .expect("sky build --target web:app");
    let log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let split = dir.join(".skyapp/web-app/.split");
    let read = |p: &str| std::fs::read_to_string(split.join(p)).unwrap_or_default();
    let back = read("backend/src/Main.sky");
    let front = read("frontend/src/Main.sky");
    let backend_ok = split.join("backend/sky-out/app").exists();
    let wasm_ok = dist_has_wasm(&split.join("frontend/dist"))
        || split.join("frontend/sky-out/main.wasm").exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "the build must succeed:\n{log}");
    assert!(
        backend_ok && wasm_ok,
        "backend + wasm frontend must be built:\n{log}"
    );
    assert!(
        front.contains("Spa.withClientCrypto"),
        "the synthesis must carry App.withClientCrypto:\n{front}"
    );
    assert!(
        front.contains("Noise.initiatorWith") && front.contains("Kx.generate"),
        "the key operations must stay in the wasm client:\n{front}"
    );
    assert!(
        !back.contains("POST /_rpc/Connect") && !back.contains("POST /_rpc/GotHandshake"),
        "the backend must have no RPC for a key operation:\n{back}"
    );
    assert!(
        back.contains(
            "spaModelToJson_ (SpaError_.redactAllForClient ({ m_ | handshake = Nothing }))"
        ) && back.contains("SpaFfi_.kernel \"Spa_modelToJson\""),
        "the SSR first paint must write the device handshake as Nothing (through \
         `Spa_modelToJson`: `Codec.auto`'s Encodable bound refuses a key type):\n{back}"
    );
    assert!(
        front.contains("({ m_ | handshake = Nothing })"),
        "the saved model must write the device handshake as Nothing:\n{front}"
    );
    assert!(
        !log.contains("Codec.auto` cannot round-trip"),
        "a cleared device-only field must not raise the SSR-embed warning:\n{log}"
    );
}

/// `withClientCrypto` with a device-only key field AND a server branch, in an
/// app with no type annotations (`tests/fixtures/spa-client-crypto-ssr`). The
/// backend's first-paint encoder derived `Codec.auto` from `init`'s value,
/// where `hs = Nothing` is a free `Maybe a` because `update` never sets it, so
/// the backend failed with [E2009] "cannot derive an element codec for this
/// `Maybe` field". With no server branch there is no first paint to encode,
/// which is why `client_crypto_std_app_builds_and_leaves_keys_out_of_the_first_paint`
/// passed. The encoder is now a top-level function annotated with the declared
/// `Model`, the key field is found from that alias (the inferred model did
/// not list it), and the running backend's first paint carries `"hs":null`.
#[test]
#[cfg(unix)]
fn a_device_key_field_with_a_server_branch_builds_and_paints_nothing() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-client-crypto-ssr"),
        &proj,
    );
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let split = proj.join(".skyapp/web-app/.split");
    let back = std::fs::read_to_string(split.join("backend/src/Main.sky")).unwrap_or_default();
    let front = std::fs::read_to_string(split.join("frontend/src/Main.sky")).unwrap_or_default();
    assert!(
        back.contains("spaSsrModelJson_ : Model -> String")
            && back
                .contains("spaModelToJson_ (SpaError_.redactAllForClient ({ m_ | hs = Nothing }))"),
        "the first-paint encoder is pinned to Model, clears the key and redacts \
         every Error (2daff8eb8):\n{back}\n{log}"
    );
    assert!(
        front.contains("spaModelFromJson_ spaModelBlank_ jsonStr_")
            && front.contains("|> SpaResult_.map (\\m_ -> { m_ | hs = Nothing })")
            && front.contains("spaModelToJson_ ({ m_ | hs = Nothing })"),
        "the client clears the key after a decode and in the saved model:\n{front}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let port = free_port();
    let back_dir = split.join("backend");
    let log_path = back_dir.join("server.log");
    let child = ChildGroup::spawn(
        Command::new(back_dir.join("sky-out/app"))
            .current_dir(&back_dir)
            .env("PORT", port.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&log_path).unwrap())
            .stderr(std::fs::File::create(back_dir.join("server.err")).unwrap()),
    )
    .expect("start the backend");
    assert!(
        wait_for_spa_backend(&log_path, 120),
        "the backend did not start"
    );
    let page = curl_body_p(port, "/").unwrap_or_default();
    drop(child);
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        page.contains(r#"{"hs":null,"note":""}"#),
        "the first paint writes the device key as null:\n{page}"
    );
}

/// A `Std.Native.*` effect is a CLIENT effect: it must stay in the wasm frontend,
/// never become a server RPC. Native capabilities (`clipboardWrite`, `share`, …)
/// reach a browser/webview-only platform API whose `//go:build !js` counterpart is
/// an `Err` stub, so routing them server-side — the fail-closed default for an
/// unknown effect — would make every call fail (this fixture's kernels once
/// generated `/_rpc/Copy` + `/_rpc/Share`, and the round-trip hit the Err stubs).
/// `classify_kernel` now maps the `Native_` family to `ClientEffect`, so the
/// frontend keeps the kernel call and the backend generates NO RPC for it.
#[test]
fn native_effects_stay_client_side_not_rpc() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            clientnative_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on a client-native app"
    );

    // The frontend KEEPS the native kernel calls in its `update` — they run in the
    // wasm client. (Both are inside a `Cmd.perform (Native.… ) Done`.)
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    assert!(
        front.contains("Native.clipboardWrite")
            && front.contains("Native.share")
            && front.contains("Native.insertAtCursor"),
        "frontend must keep the Std.Native kernel calls (they run client-side)"
    );

    // The definitive proof it was NOT server-routed: the backend generates NO RPC
    // ENDPOINT for the native effects (a server-routed effect emits
    // `Server.api "POST /_rpc/<Msg>"`). It must still serve the static assets.
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        !back.contains("POST /_rpc/"),
        "a client-native effect must NOT generate an RPC endpoint on the backend"
    );
    assert!(
        back.contains("SpaServer_.static \"/\" \"../frontend/dist\""),
        "backend must still serve the frontend's static assets"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// The generated backend's DEFAULT port must match the port the generated
/// desktop / iOS / Android shells load, or a user who starts the backend bare
/// (`./app`, no PORT) and launches a shell lands on a dead port. Regression: the
/// backend defaulted to 8971 while every shell baked 8951, so the mobile shells
/// could not reach the backend on its own default. Both sides now default 8951.
#[test]
fn backend_default_port_matches_the_generated_shell() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            clientnative_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("getenvOr \"PORT\" \"8951\""),
        "backend serverPort must default to 8951 (the shells' port), got:\n{}",
        back.lines()
            .filter(|l| l.contains("PORT"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    // The shell generator must default to the SAME port, or the two drift apart
    // again. The shells' default address (`app_url.rs`, used by the iOS /
    // Android / desktop templates when neither `App.withAppUrl` nor
    // `SKY_APP_URL` is set) is built from `DEFAULT_PORT`. Pin them together.
    let app_url_rs = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app_url.rs"),
    )
    .unwrap();
    assert!(
        app_url_rs.contains("pub const DEFAULT_PORT: u16 = 8951;"),
        "the generated shells (app_url.rs) must default to the same 8951 the backend serves"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// An app that imports an EXTERNAL Sky library (a `.skydeps/` package) must
/// survive spa-split: the generated frontend/backend need the `[dependencies]`
/// section AND a copy of the `.skydeps/` tree, or they can't rebuild the import.
/// Regression: before this, spa-split emitted a fixed manifest and copied only the
/// project's own src/, so a third-party import analysed fine but the generated
/// projects failed to resolve it. `.skydeps/` is gitignored, so the lib is
/// constructed here rather than checked in.
#[test]
fn spa_split_carries_external_sky_dependencies() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    let slug = "github.com_test_sky-greet";

    // The fetched library (as `sky add --sky` would leave it under .skydeps/).
    let lib_src = proj.join(".skydeps").join(slug).join("src/Ext");
    std::fs::create_dir_all(&lib_src).unwrap();
    std::fs::write(
        lib_src.join("Greet.sky"),
        "module Ext.Greet exposing (greet)\n\n\
         import Sky.Core.Prelude exposing (..)\n\n\
         greet : String -> String\ngreet name =\n    \"Hi from the lib, \" ++ name\n",
    )
    .unwrap();

    // The consumer project declaring the dependency + importing it.
    std::fs::write(
        proj.join("sky.toml"),
        "name = \"extdep\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n\
         [source]\nroot = \"src\"\n\n[dependencies]\n\"github.com/test/sky-greet\" = \"latest\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(proj.join("src")).unwrap();
    let main_sky = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.Spa as Spa
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui
import Std.Html exposing (Html)
import Ext.Greet exposing (greet)


type alias Model =
    { who : String }


type Msg
    = Noop


init : () -> ( Model, Cmd Msg )
init _ =
    ( { who = "Sky" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Noop ->
            ( model, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout [] (Ui.text (greet model.who))


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


main : Task Error ()
main =
    Spa.app
        (Spa.config
            { init = init, update = update, view = view, subscriptions = subscriptions }
        )
"#;
    std::fs::write(proj.join("src/Main.sky"), main_sky).unwrap();

    let out = proj.join("dist");
    let status = Command::new(SKY)
        .args([
            "spa-split",
            proj.join("src/Main.sky").to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "spa-split should succeed on an app with an external dep"
    );

    // The generated frontend must declare the dep AND carry its .skydeps source.
    let front_toml = std::fs::read_to_string(out.join("frontend/sky.toml")).unwrap();
    assert!(
        front_toml.contains("[dependencies]") && front_toml.contains("github.com/test/sky-greet"),
        "generated frontend manifest must carry [dependencies], got:\n{front_toml}"
    );
    assert!(
        out.join("frontend/.skydeps")
            .join(slug)
            .join("src/Ext/Greet.sky")
            .is_file(),
        "generated frontend must carry the .skydeps source tree"
    );
    // And the same for the backend.
    let back_toml = std::fs::read_to_string(out.join("backend/sky.toml")).unwrap();
    assert!(
        back_toml.contains("github.com/test/sky-greet"),
        "generated backend manifest must carry [dependencies] too"
    );

    // The real proof: the generated frontend BUILDS (resolves the import).
    if required(Need::Go, have_go()) {
        let build = Command::new(SKY)
            .args(["build", "src/Main.sky"])
            .current_dir(out.join("frontend"))
            .status()
            .expect("run sky build (frontend)");
        assert!(
            build.success(),
            "generated frontend must build with the external import resolved"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A REAL one-project app: the todos app (Model `{ todos : List Todo, draft }`,
/// Msg `DraftChanged String | Add | Toggle Int | Remove Int`, user-defined
/// `todoCodec`/`todoListCodec`). Exercises the generalised generator:
///   * **Msg-arg Req fields** — `Toggle Int` / `Remove Int` put a typed `id :
///     Int` into the request; the backend reconstructs `update (Toggle p.id) m`;
///     the frontend sends `{ id = id }`.
///   * **Non-primitive field codecs** — `todos : List Todo` wires to the user's
///     `todoListCodec`, which (with `Todo` + `todoCodec`) is COPIED into Shared.
#[test]
fn generalises_to_a_real_app_with_msg_args_and_nonprimitive_codecs() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            todos_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on the todos app"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let front_shared = std::fs::read_to_string(out.join("frontend/src/Shared.sky")).unwrap();

    // --- Msg-arg Req fields: `Toggle Int` → `ToggleReq { id : Int }` + codec ---
    assert!(
        shared.contains("type alias ToggleReq") && shared.contains("id : Int"),
        "ToggleReq must carry the typed Msg arg `id : Int`:\n{shared}"
    );
    assert!(
        shared.contains("toggleReqCodec")
            && shared.contains("SpaCodec_.field \"id\" .id SpaCodec_.int"),
        "toggleReqCodec must encode the Msg arg with a real codec"
    );
    // Backend RECONSTRUCTS the Msg with the wire arg, not a bare ctor.
    assert!(
        find_backend_update(&back, "Toggle", "Toggle p.id", "m").is_some(),
        "backend must reconstruct `update (Toggle p.id) m`:\n{back}"
    );
    // Frontend SENDS the Msg arg.
    // The id is an element of the server's `todos` (v0.33.0, Carried): the
    // client sends a witness of it in the URL fragment beside the Msg arg.
    assert!(
        front.contains("SpaLib_.rpcHold toggleReqCodec toggleRespCodec (\"/_rpc/Toggle#sky-w=\"")
            && front.contains("SpaLib_.trustWitness")
            && front.contains("{ id = id } AppliedToggle"),
        "frontend must send the Msg arg and its witness to the RPC:\n{front}"
    );

    // --- Non-primitive field codecs: `todos : List Todo` → user codec, copied ---
    assert!(
        shared.contains("todos : List Todo"),
        "the response field keeps its surface type `List Todo` (not `List any`):\n{shared}"
    );
    assert!(
        shared.contains("SpaCodec_.field \"todos\" .todos todoListCodec"),
        "the todos field must wire to the user's `todoListCodec`, not a placeholder"
    );
    // The user's type + codecs are COPIED into Shared (so both projects share one).
    assert!(
        shared.contains("type alias Todo =")
            && shared.contains("todoCodec =")
            && shared.contains("todoListCodec ="),
        "Shared must copy the user's Todo type + todoCodec + todoListCodec"
    );
    // …and therefore NOT be re-declared in either project's Main (duplicate def).
    assert!(
        !back.contains("type alias Todo ="),
        "backend Main must NOT re-declare Todo (it comes from Shared)"
    );
    assert!(
        !front.contains("todoListCodec ="),
        "frontend Main must NOT re-declare todoListCodec (it comes from Shared)"
    );

    // --- SECURITY: no server effect / tainted helper in the client ---
    for needle in ["File.", "loadTodos", "saveTodos", "Db.", "System."] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`"
        );
        assert!(
            !front_shared.contains(needle),
            "SECURITY LEAK: frontend/src/Shared.sky contains `{needle}`"
        );
    }

    // --- Both build (Go-gated). Backend native, frontend wasm. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(backend_build.success(), "todos backend must build natively");
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "todos frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// A MULTI-MODULE app (docs/skyspa/auto-split.md §17): the todos app split
/// across `Main` (Model/Msg/TEA loop) + a PURE `Domain` (Todo type + codecs) +
/// an EFFECTFUL `Store` (File load/save). The generator must:
///   * copy the pure `Domain` module into BOTH trees (frontend + backend);
///   * route the server-tainted `Store` module to the BACKEND ONLY, and NEVER
///     emit it — or an import of it — into the wasm frontend (the security spine);
///   * have `Shared` reference the sibling codec (`todoListCodec`) by IMPORTING
///     `Domain` rather than re-copying it;
///   * still wire the RPCs (Msg-arg Req fields, non-primitive codecs) as it does
///     for a single-module app.
#[test]
fn splits_a_multi_module_app_routing_pure_and_effectful_modules() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            multimodule_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on a multi-module app (no longer refused)"
    );

    // --- Module routing: pure `Domain` → both trees, effectful `Store` → backend only. ---
    assert!(
        out.join("backend/src/Domain.sky").is_file()
            && out.join("frontend/src/Domain.sky").is_file(),
        "the PURE Domain module must be copied into BOTH trees"
    );
    assert!(
        out.join("backend/src/Store.sky").is_file(),
        "the effectful Store module must be present in the backend"
    );
    assert!(
        !out.join("frontend/src/Store.sky").exists(),
        "SECURITY LEAK: the server-tainted Store module must NOT be in the frontend"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let front_shared = std::fs::read_to_string(out.join("frontend/src/Shared.sky")).unwrap();

    // --- Shared IMPORTS the sibling codec's module (Domain), does NOT re-copy it. ---
    assert!(
        shared.contains("import Domain"),
        "Shared must import the sibling Domain module for the codec/type:\n{shared}"
    );
    assert!(
        shared.contains("import Domain as SpaTy_Domain_")
            && shared.contains("SpaCodec_.field \"todos\" .todos SpaTy_Domain_.todoListCodec"),
        "the todos field must wire to the sibling `todoListCodec`, qualified:\n{shared}"
    );
    assert!(
        !shared.contains("type alias Todo ="),
        "Shared must NOT re-declare Todo — it comes from the imported Domain module"
    );

    // --- Frontend must NOT import the backend-only Store module. ---
    assert!(
        !front.contains("import Store"),
        "SECURITY LEAK: frontend/src/Main.sky imports the backend-only Store module:\n{front}"
    );

    // --- SECURITY: no server effect / tainted helper / effectful module in the client. ---
    for needle in [
        "File.",
        "loadTodos",
        "saveTodos",
        "Store.",
        "Db.",
        "System.",
    ] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`"
        );
        assert!(
            !front_shared.contains(needle),
            "SECURITY LEAK: frontend/src/Shared.sky contains `{needle}`"
        );
        assert!(
            !std::fs::read_to_string(out.join("frontend/src/Domain.sky"))
                .unwrap()
                .contains(needle),
            "SECURITY LEAK: frontend/src/Domain.sky contains `{needle}`"
        );
    }

    // --- The backend keeps the effects + reconstructs the Msg-arg RPCs. ---
    assert!(
        std::fs::read_to_string(out.join("backend/src/Store.sky"))
            .unwrap()
            .contains("File."),
        "backend Store must keep the File effect (it runs it server-side)"
    );
    assert!(
        find_backend_update(&back, "Toggle", "Toggle p.id", "m").is_some(),
        "backend must reconstruct `update (Toggle p.id) m`:\n{back}"
    );
    // The id is an element of the server's `todos` (v0.33.0, Carried): the
    // client sends a witness of it in the URL fragment beside the Msg arg.
    assert!(
        front.contains("SpaLib_.rpcHold toggleReqCodec toggleRespCodec (\"/_rpc/Toggle#sky-w=\"")
            && front.contains("SpaLib_.trustWitness")
            && front.contains("{ id = id } AppliedToggle"),
        "frontend must send the Msg arg and its witness to the RPC:\n{front}"
    );

    // --- Both build (Go-gated). Backend native, frontend wasm. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "multi-module backend must build natively"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "multi-module frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

// The `Msg` union, the wire record `Item` and the `Model` all live in ONE module
// (`Types`), and sibling modules read `Types` via `exposing (..)`. Injecting the
// `Applied<Msg>` RPC variants into `Types` makes it import `Shared`, so `Shared`
// must NOT import `Types` back. The split resolves the would-be cycle (E1010) by
// giving `Shared` its OWN copy of `Item` + `itemCodec`; because a record
// `type alias` is structural, the model field (`Types.Item`) and the RPC response
// field (`Shared.Item`) unify, so the round-trip is sound. Regression for the
// deleted "Move `Msg` into its own module" refusal.
#[test]
fn splits_a_module_that_co_locates_msg_with_its_wire_types() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            msg_with_wire_types_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split MUST succeed when `Msg` co-locates with its wire types (the E1010 refusal is deleted)"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let front_types = std::fs::read_to_string(out.join("frontend/src/Types.sky")).unwrap();
    let back_types = std::fs::read_to_string(out.join("backend/src/Types.sky")).unwrap();
    let front_main = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let back_main = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();

    // --- Shared OWNS the wire type + codec, and never imports the Msg module. ---
    assert!(
        shared.contains("type alias Item =") && shared.contains("itemCodec"),
        "Shared must OWN a copy of the co-located `Item` + `itemCodec`:\n{shared}"
    );
    assert!(
        !shared.contains("import Types"),
        "NO CYCLE: Shared must NOT import the Msg module `Types` (Types imports Shared):\n{shared}"
    );

    // --- The Msg module imports Shared for the injected `Applied<Msg>` variants,
    //     and still resolves `Item` for its `exposing (..)` consumers. ---
    assert!(
        front_types.contains("import Shared") && front_types.contains("AppliedSave"),
        "frontend Types must import Shared and carry the injected Applied<Msg> variant:\n{front_types}"
    );
    assert!(
        front_types.contains("type alias Item ="),
        "frontend Types must keep `Item` so its `exposing (..)` consumers still resolve it:\n{front_types}"
    );
    // Neither tree may pull the wire type from BOTH Types and Shared unqualified
    // (that would be an ambiguous double-import). The entry imports Shared with an
    // explicit exposing list that excludes the copied names it already reads from
    // `Types exposing (..)`.
    assert!(
        !front_main.contains("import Shared exposing (..)"),
        "frontend Main must import Shared with an explicit list (not `..`) to avoid an ambiguous `Item`:\n{front_main}"
    );
    assert!(
        !back_main.contains("import Shared exposing (..)"),
        "backend Main must import Shared with an explicit list (not `..`) to avoid an ambiguous `Item`:\n{back_main}"
    );

    // --- SECURITY: the File effect never reaches the frontend. ---
    for needle in ["File.", "loadItems", "saveItems"] {
        assert!(
            !front_main.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`:\n{front_main}"
        );
    }

    // backend Types stays a normal module (the wire type lives there for the
    // native server too).
    assert!(
        back_types.contains("type alias Item ="),
        "backend Types keeps `Item`:\n{back_types}"
    );

    // --- Both build (Go-gated). This is the type-identity proof: the model field
    //     `items : List Item` (Types.Item) and the RPC response field
    //     `items : List Item` (Shared.Item) must reconcile, or `go build` fails. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "backend must build natively (proves Types.Item unifies with Shared.Item on the RPC fold)"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "frontend must build to wasm (proves the client-side fold unifies too)"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

// A NOMINAL `union` (`Page`) is declared in the `Msg` module (`Types`) and rides
// the RPC wire as a `Model` field (`page : Page`); a server branch writes it, and
// a view sibling reads `Types exposing (..)` and references it. A union cannot be
// duplicated copy-and-leave (two same-named unions never unify), so `Shared` must
// OWN the single definition: it declares `Page` ONCE, `Types` strips its `Page`
// declaration, and every consumer (the entry, the Msg module, the view sibling)
// imports `Page(..)` from `Shared`. Regression for the deleted "cannot auto-split:
// the wire needs the union type `Page`" refusal — the case must now SUCCEED and
// both trees build (the single-definition identity proof).
#[test]
fn splits_a_module_whose_wire_rides_a_nominal_union_by_owning_it_in_shared() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            union_wire_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split MUST succeed when a wire-riding NOMINAL union lives in the Msg module (the union refusal is deleted; Shared OWNS the union)"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let front_types = std::fs::read_to_string(out.join("frontend/src/Types.sky")).unwrap();
    let back_types = std::fs::read_to_string(out.join("backend/src/Types.sky")).unwrap();
    let front_view = std::fs::read_to_string(out.join("frontend/src/View.sky")).unwrap();
    let back_view = std::fs::read_to_string(out.join("backend/src/View.sky")).unwrap();
    let front_main = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let back_main = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();

    // --- Shared declares `Page` ONCE (the single definition) and never imports
    //     the Msg module `Types`. ---
    assert!(
        shared.contains("type Page")
            && shared.contains("HomePage")
            && shared.contains("AccountPage"),
        "Shared must declare the `Page` union (its single definition):\n{shared}"
    );
    assert!(
        !shared.contains("import Types"),
        "NO CYCLE: Shared must NOT import the Msg module `Types`:\n{shared}"
    );

    // --- NO module declares `Page` twice: the Msg module strips its declaration,
    //     and every reference resolves to Shared's copy. ---
    for (label, src) in [
        ("frontend Types", &front_types),
        ("backend Types", &back_types),
        ("frontend View", &front_view),
        ("backend View", &back_view),
        ("frontend Main", &front_main),
        ("backend Main", &back_main),
    ] {
        assert!(
            !src.contains("type Page"),
            "{label} must NOT re-declare `Page` (Shared owns the single definition):\n{src}"
        );
    }

    // --- The Msg module imports `Page(..)` from Shared (its `Model` field + the
    //     `pathOf` helper reference it), and keeps its `Msg` union + `Model`. ---
    for (label, src) in [
        ("frontend Types", &front_types),
        ("backend Types", &back_types),
    ] {
        assert!(
            src.contains("import Shared exposing (") && src.contains("Page(..)"),
            "{label} must import `Page(..)` from Shared:\n{src}"
        );
        assert!(
            src.contains("type alias Model ="),
            "{label} must keep `Model` (a structural record):\n{src}"
        );
    }
    assert!(
        front_types.contains("AppliedDoSignIn"),
        "frontend Types must carry the injected Applied<Msg> variant:\n{front_types}"
    );

    // --- The view sibling imports `Page(..)` from Shared in BOTH trees, because
    //     `Types exposing (..)` no longer surfaces the moved union. ---
    for (label, src) in [("frontend View", &front_view), ("backend View", &back_view)] {
        assert!(
            src.contains("import Shared exposing (") && src.contains("Page(..)"),
            "{label} must import `Page(..)` from Shared (its `case`/annotation reference it):\n{src}"
        );
    }

    // --- The entry imports `Page(..)` from Shared (it writes `Page` ctors), with
    //     an explicit exposing list (not `..`). ---
    for (label, src) in [("frontend Main", &front_main), ("backend Main", &back_main)] {
        assert!(
            !src.contains("import Shared exposing (..)"),
            "{label} must import Shared with an explicit list, not `..`:\n{src}"
        );
        assert!(
            src.contains("Page(..)"),
            "{label} must import `Page(..)` from Shared:\n{src}"
        );
    }

    // --- SECURITY: the File effect never reaches the frontend. ---
    for needle in ["File.", "writeFile"] {
        assert!(
            !front_main.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`:\n{front_main}"
        );
    }

    // --- Both build (Go-gated). This is the single-definition identity proof: the
    //     model field `page : Page` (now Shared.Page) and the RPC response field
    //     `page : Page` (Shared.Page) resolve to the SAME type, or `go build`
    //     fails. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "backend must build natively (proves every `Page` reference resolves to Shared's single definition)"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "frontend must build to wasm (proves the client-side fold resolves to Shared.Page too)"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// A `Codec <T>` binding that lives in a MIXED module (one that ALSO owns a
/// server effect) is itself PURE, and the wire needs it. Before this fix the
/// codec registry scanned only the entry + PURE sibling modules, so a `List
/// Item` field whose `itemCodec` lived beside a `File` effect fell through to
/// `no codec for a field of type any`.
///
/// Until v0.30.0 the split COPIED the codec and its type into `Shared`. Now
/// `Shared` imports the module under a generated alias and names the codec in
/// place (`SpaTy_Data_.itemCodec`): the wasm client gets the module's client
/// SUBSET (§23), which keeps `Item` and `itemCodec` and drops every server
/// def, and the backend gets the whole module. The security property is
/// unchanged: no server effect reaches the client.
#[test]
fn splits_a_mixed_module_codec_by_naming_it_in_place() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            mixed_codec_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed with the mixed-module codec (was: `no codec for a field of type any`)"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let front_shared = std::fs::read_to_string(out.join("frontend/src/Shared.sky")).unwrap();
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();

    // --- Shared names the mixed-module codec in place, through its alias. ---
    assert!(
        shared.contains("import Data as SpaTy_Data_")
            && !shared.contains("type alias Item =")
            && !shared.contains("itemCodec ="),
        "Shared must import `Data` qualified and copy nothing from it:\n{shared}"
    );
    assert!(
        shared.contains("SpaCodec_.field \"items\" .items (SpaCodec_.list SpaTy_Data_.itemCodec)"),
        "the items field must wire to `Codec.list SpaTy_Data_.itemCodec`:\n{shared}"
    );

    // --- The server File effect must be routed backend-only; Data stays backend. ---
    assert!(
        out.join("backend/src/Data.sky").is_file(),
        "the mixed Data module must be present in the backend (it runs the File effect)"
    );

    // --- SECURITY: no server effect / tainted helper leaks into the client. ---
    for needle in ["File.", "loadItems", "saveItems", "Db.", "System."] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`:\n{front}"
        );
        assert!(
            !front_shared.contains(needle),
            "SECURITY LEAK: frontend/src/Shared.sky contains `{needle}`:\n{front_shared}"
        );
    }
    // The client copy of `Data` is its subset: the type and the pure codec,
    // no server def and no server-only import.
    let front_data = std::fs::read_to_string(out.join("frontend/src/Data.sky")).unwrap();
    assert!(
        front_data.contains("type alias Item")
            && front_data.contains("itemCodec =")
            && !front_data.contains("import Shared"),
        "the client subset of `Data` keeps its type and pure codec:\n{front_data}"
    );
    // The module's header comment names the server functions; the code may not.
    let front_data_code: String = front_data
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    for needle in ["File.", "loadItems", "saveItems", "import Sky.Core.File"] {
        assert!(
            !front_data_code.contains(needle),
            "SECURITY LEAK: frontend/src/Data.sky contains `{needle}`:\n{front_data}"
        );
    }

    // --- The backend keeps the effect + carries the codec via Shared (no clash). ---
    assert!(
        std::fs::read_to_string(out.join("backend/src/Data.sky"))
            .unwrap()
            .contains("File."),
        "backend Data must keep the File effect (it runs it server-side)"
    );
    assert!(
        back.contains("import Shared exposing (") && back.contains("saveRespCodec"),
        "backend Main imports Shared for the wire codecs (explicit exposing list):\n{back}"
    );

    // --- Both build (Go-gated). Backend native, frontend wasm. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "mixed-codec backend must build natively"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "mixed-codec frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// An `Error` value MAY cross the Sky.Spa RPC wire by DEFAULT — it must
/// serialise, not be refused. A server branch whose payload is
/// `Result Error String` (the `Cmd.perform … Sent` shape, e.g. shop-app's
/// `EmailSent (Result Error String)`) must wire through the stdlib
/// `Codec.result` + `Codec.error` with NO hand-written app codec. Before this fix
/// the resolver had no `Result`/`Error` arm and refused with `no codec for a
/// field of type Result Error String`. The two-level-error concern is satisfied
/// off-wire: logging stays a server effect (`Std.Log`) and an app controls
/// handling via `App.withRpcError` — so the wire itself must round-trip.
#[test]
fn wires_a_result_error_payload_through_the_stdlib_error_codec() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            error_wire_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split must SUCCEED wiring a `Result Error String` payload (was: `no codec for a field of type Result Error String`)"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let front_shared = std::fs::read_to_string(out.join("frontend/src/Shared.sky")).unwrap();

    // --- Shared wires the field via the stdlib Result + Error codecs. ---
    assert!(
        shared.contains("outcome : Result Error String"),
        "the RPC field keeps its `Result Error String` surface type:\n{shared}"
    );
    assert!(
        shared.contains("(SpaCodec_.result (SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error) SpaCodec_.string)"),
        "the `Result Error String` field must wire to `Codec.result Codec.error Codec.string`:\n{shared}"
    );
    // --- No hand-written codec was needed / copied (the stdlib provides it). ---
    assert!(
        !shared.contains("errorCodec") && !shared.contains("resultCodec"),
        "no app-level Error/Result codec should be copied — Shared references the stdlib `Codec.error`/`Codec.result`:\n{shared}"
    );
    // --- The Secret/Set fail-closed refusal is untouched (no false refusal here). ---
    assert!(
        !shared.contains("Secret") && !shared.contains("Set "),
        "the error-wire fixture carries no Secret/Set — none should appear:\n{shared}"
    );

    // --- SECURITY: no server effect leaks into the client Shared. ---
    for needle in ["File.", "audit.txt", "Db.", "System."] {
        assert!(
            !front_shared.contains(needle),
            "SECURITY LEAK: frontend/src/Shared.sky contains `{needle}`:\n{front_shared}"
        );
    }

    // --- Both build (Go-gated). Backend native, frontend wasm. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "error-wire backend must build natively"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "error-wire frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// v0.28.0: a typed AI failure crosses the Sky.Spa wire. The model call is a
/// server effect (a slot holds server settings and secrets); its `Err` is an
/// `Error` carrying a `Domain` failure, wired by the stdlib `Codec.error`; and
/// the client reads it with `Std.Ai.Failure.fromError`, which is pure, so that
/// branch stays on the client and no AI kernel reaches the wasm.
#[test]
fn a_typed_ai_failure_crosses_the_wire_and_is_read_on_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            ai_failure_wire_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split must split an app that reads Std.Ai.Failure on the client"
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let front_shared = std::fs::read_to_string(out.join("frontend/src/Shared.sky")).unwrap();
    assert!(
        shared.contains("(SpaCodec_.result (SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error) SpaCodec_.string)"),
        "the answer's `Result Error String` must wire through the stdlib Error codec:\n{shared}"
    );
    assert!(
        front.contains("Failure.fromError"),
        "the typed failure is read on the client (Std.Ai.Failure is pure):\n{front}"
    );
    for needle in ["Endpoint.", "Provider.chat", "Ai_endpointPost"] {
        assert!(
            !front.contains(needle) && !front_shared.contains(needle),
            "SECURITY LEAK: the client carries the server's model call (`{needle}`):\n{front}\n{front_shared}"
        );
    }

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "ai-failure-wire backend must build natively"
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "ai-failure-wire frontend (Std.Ai.Failure) must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// A plain RECORD payload crosses the Sky.Spa wire with NO hand-written codec:
/// the split AUTO-DERIVES one (§14 #2, option B). The fixture reproduces
/// shop-app's `OrderFinalized (Result Error CheckoutResult)` — a
/// server-result Msg carries a `Result Error Receipt` where `Receipt` is a plain
/// record with MIXED fields (String, Int, `Maybe`, `List`, and a NESTED record
/// `Address`). Before the fix the record solved to a structural row and the split
/// failed with `no codec for a field of type any`. The fix synthesises a
/// nominally-annotated blank + `Codec.auto` and copies `Receipt` + `Address` into
/// `Shared`; the `Codec.auto` codec ROUND-TRIPS (the SSR model embed relies on
/// the same property), which the build legs prove end-to-end.
#[test]
fn auto_derives_a_record_codec_for_a_plain_record_wire_field() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let output = Command::new(SKY)
        .args([
            "spa-split",
            auto_record_codec_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        output.status.success(),
        "sky spa-split must SUCCEED by AUTO-DERIVING a `Codec.auto` codec for the plain record `Receipt` (was: `no codec for a field of type any`), got:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();

    // --- The nominally-annotated blank + auto codec are synthesised. ---
    assert!(
        shared.contains("blankReceipt_ : Receipt"),
        "Shared must synthesise a NOMINALLY-annotated blank `blankReceipt_ : Receipt` (an inline unannotated literal erases element types):\n{shared}"
    );
    assert!(
        shared.contains("autoReceiptCodec_ =") && shared.contains("SpaCodec_.auto blankReceipt_"),
        "Shared must derive `autoReceiptCodec_ = Codec.auto blankReceipt_`:\n{shared}"
    );
    // --- The record (and its NESTED record) are copied into Shared. ---
    assert!(
        shared.contains("type alias Receipt =") && shared.contains("type alias Address ="),
        "Shared must COPY `Receipt` AND the nested `Address` it references:\n{shared}"
    );
    // --- The wire field wires through the derived codec (wrapped by Result). ---
    assert!(
        shared.contains("(SpaCodec_.result (SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error) autoReceiptCodec_)"),
        "the `Result Error Receipt` field must wire `Codec.result Codec.error autoReceiptCodec_`:\n{shared}"
    );
    // --- The mixed field defaults are sound (String/Int/Maybe/List/nested). ---
    for needle in [
        "orderId = \"\"",
        "amountMinor = 0",
        "note = Nothing",
        "tags = []",
    ] {
        assert!(
            shared.contains(needle),
            "blankReceipt_ must default `{needle}`:\n{shared}"
        );
    }
    // --- The Secret/Set fail-closed refusal is NOT falsely tripped here. ---
    assert!(
        !shared.contains("Secret") && !shared.contains("Set "),
        "this fixture carries no Secret/Set — none should appear:\n{shared}"
    );

    // --- Both trees BUILD (Go-gated). The build IS the round-trip proof: the ---
    // --- backend embeds the SSR model and the frontend decodes it symmetrically. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "auto-record-codec backend must build natively (the derived codec must type-check)"
    );
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "auto-record-codec frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Every generated wire type is closed: no `any`, no free type variable. Since
/// the wire dedupe, one annotated builder (`spaModelWireFields_`) is shared by
/// every whole-model request with Msg args, so an open type there is one fixed
/// type for all of them (the value restriction) and the backend failed
/// `[E2012]` ("the one type of `a`") at each `Codec.inline` use. The fixture
/// has the two shapes that left a type open:
///
/// * a record alias with a type parameter (`Paged a`) used at two types in the
///   Model and as a Msg argument, with no app codec: the split wrote the bare
///   `Paged`, leaving `a` free. Each use now gets its own codec, named with its
///   argument (`Paged Item`, `Paged String`).
/// * an unannotated codec binding (`productListCodec = Codec.list
///   productCodec`): the split named its type with `render_ty`, which writes a
///   record as `any`, so the Model wire held `products : List any`. It is now
///   `List Product`.
/// * an annotated codec in another module (`Data.presetCodec`) under a doc
///   comment holding a colon: the annotation reader split at the comment's
///   colon, lost the surface, and every codec the split composes over it
///   (`Codec.list`, `Codec.maybe`, `Codec.dict`, nested) carried `any`.
#[test]
fn generated_wire_types_name_every_type_they_hold() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let output = Command::new(SKY)
        .args([
            "spa-split",
            wire_type_names_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        output.status.success(),
        "sky spa-split must split an app whose wire holds these types, got:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    for want in [
        "blankPaged_Item_ : Paged Item",
        "autoPaged_ItemCodec_ : SpaCodec_.Codec (Paged Item)",
        "autoPaged_StringCodec_ : SpaCodec_.Codec (Paged String)",
        "items : Paged Item",
        "names : Paged String",
        "type alias Item =",
        "products : List Product",
        // `Preset` is declared in `Types`, which `Shared` imports under a
        // generated alias (v0.30.0): a type of another module is named
        // qualified, never through an `exposing (..)` import.
        "hits : List SpaTy_Types_.Preset",
        "pick : Maybe SpaTy_Types_.Preset",
        "slots : List (Maybe SpaTy_Types_.Preset)",
        "groups : Maybe (List SpaTy_Types_.Preset)",
        "byCode : Dict String SpaTy_Types_.Preset",
        "SpaTy_Data_.presetCodec",
    ] {
        assert!(
            shared.contains(want),
            "Shared must name each use of `Paged` with its argument (`{want}`):\n{shared}"
        );
    }
    for line in shared.lines() {
        let t = line.trim_end();
        if t.trim_start().starts_with("--") {
            continue;
        }
        assert!(
            !t.ends_with(": Paged") && !t.ends_with("Codec Paged"),
            "no generated annotation may name `Paged` without its argument (`{t}`):\n{shared}"
        );
        assert!(
            !t.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w == "any"),
            "no generated type may hold `any` (`{t}`):\n{shared}"
        );
    }

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }
    for (leg, args) in [
        ("backend", vec!["check", "src/Main.sky"]),
        ("frontend", vec!["check", "--target", "web", "src/Main.sky"]),
    ] {
        let run = Command::new(SKY)
            .args(&args)
            .current_dir(out.join(leg))
            .output()
            .expect("run sky check");
        assert!(
            run.status.success(),
            "the {leg} of the split must type-check and build:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&out);
}

/// The auto-derive fails CLOSED, with an actionable message, when the wire field
/// is a BARE top-level data-carrying union. `Codec.auto` has no decode/rebuild
/// path for a bare ADT (only a record's FIELDS decode an ADT), so the split must
/// refuse — telling the user to declare a top-level `Codec <T>` — rather than
/// emit a codec that will not round-trip. (A union NESTED in a record is fine.)
#[test]
fn refuses_a_bare_data_carrying_union_wire_field_with_an_actionable_error() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let output = Command::new(SKY)
        .args([
            "spa-split",
            bare_adt_wire_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        !output.status.success(),
        "sky spa-split must FAIL CLOSED on a bare data-carrying union wire field"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("cannot DECODE a bare data-carrying union"),
        "the error must explain WHY a bare ADT cannot cross the wire:\n{combined}"
    );
    assert!(
        combined.contains("Define a top-level `Codec Outcome` binding"),
        "the error must be ACTIONABLE — naming the type + the fix:\n{combined}"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// C-10: `sky check` ≡ `sky build` for a split target. A direct `Spa.app`
/// entry whose server branch carries a bare data-carrying union is refused by
/// `sky check` with the build's own diagnostic, in text and in json. Before
/// v0.27.0 the check passed and only the build failed.
#[test]
fn sky_check_refuses_what_the_split_refuses_for_a_spa_entry() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = scratch();
    let _ = std::fs::remove_dir_all(&dir);
    copy_tree(
        &bare_adt_wire_fixture_entry()
            .parent()
            .unwrap()
            .parent()
            .unwrap(),
        &dir,
    );
    let out = Command::new(SKY)
        .args(["check", "src/Main.sky"])
        .current_dir(&dir)
        .output()
        .expect("sky check");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "sky check must fail as the build does:\n{log}"
    );
    assert!(
        log.contains("cannot DECODE a bare data-carrying union"),
        "{log}"
    );
    assert!(
        log.contains("docs/migration/v0.27.md#sky-check-runs-the-spa-split"),
        "the refusal links the migration guide: {log}"
    );
    let out = Command::new(SKY)
        .args(["check", "--format", "json", "src/Main.sky"])
        .current_dir(&dir)
        .output()
        .expect("sky check --format json");
    let json = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{json}");
    assert!(
        json.contains("cannot DECODE a bare data-carrying union") && json.contains("\"ok\":false"),
        "the json stream carries the split's diagnostic:\n{json}"
    );
    assert!(
        !dir.join(".split").exists(),
        "a check writes no split into the project"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const STD_APP_WIRE: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Dict as Dict exposing (Dict)
import Sky.Core.File as File
import Sky.Core.String as String
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type Filter
    = All
    | Tagged String


type alias Model =
    { counts : Dict String Int
    , FIELD
    }


type Msg
    = Bump String


init : () -> ( Model, Cmd Msg )
init _ =
    ( { counts = Dict.empty, INIT }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Bump k ->
            -- SERVER: a File effect keeps this arm on the backend, so the
            -- model fields it writes cross the wire.
            let
                _ =
                    Task.run (File.writeFile "audit.txt" k)
            in
            ( { model | counts = Dict.insert k 1 model.counts, WRITE }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.column []
        [ Ui.text (String.fromInt (Dict.size model.counts))
        , Ui.button [] { onPress = Just (Bump "a"), label = Ui.text "bump" }
        ]


main : Task Error ()
main =
    App.run
        (App.app
            { init = init
            , update = update
            , view = view
            , subscriptions = \_ -> Sub.none
            }
            |> App.withNotFound ()
        )
"#;

fn std_app_wire(extra_field: &str, init: &str, write: &str) -> PathBuf {
    let src = STD_APP_WIRE
        .replace("FIELD", extra_field)
        .replace("INIT", init)
        .replace("WRITE", write);
    let dir = scratch_std_app("c10", &src);
    let toml = std::fs::read_to_string(dir.join("sky.toml")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        format!("{toml}\n[app]\ntarget = \"web:app\"\n"),
    )
    .unwrap();
    dir
}

/// C-10 on a Std.App entry with `[app] target = "web:app"`: a bare
/// data-carrying union model field written by a server arm is refused by
/// `sky check`, as by `sky build`.
#[test]
fn sky_check_refuses_what_the_split_refuses_for_a_web_app_target() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = std_app_wire("filter : Filter", "filter = All", "filter = Tagged k");
    let out = Command::new(SKY)
        .args(["check", "src/Main.sky"])
        .current_dir(&dir)
        .output()
        .expect("sky check");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "sky check must refuse the split:\n{log}"
    );
    assert!(
        log.contains("no codec") || log.contains("cannot DECODE"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// C-10: a `Dict String Int` model field crosses the Sky.Spa wire through the
/// new `Codec.dict`, so both `sky check` and `sky build --target web:app`
/// accept it. Before v0.27.0 the check passed, the build failed, and the hint
/// asked for an unparsable `Codec Dict String Int` binding.
#[test]
fn a_dict_model_field_crosses_the_spa_wire() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = std_app_wire("note : String", "note = \"\"", "note = k");
    for args in [
        vec!["check", "src/Main.sky"],
        vec!["build", "--target", "web:app", "src/Main.sky"],
    ] {
        let out = Command::new(SKY)
            .args(&args)
            .current_dir(&dir)
            .output()
            .expect("sky");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "sky {args:?}:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Server→client PUSH (SSE): the shared-counter fixture uses `Cmd.publish` +
/// `Sub.subscribeTopic`, so the generator must turn on push mode — a shared
/// broker, publish-interpreting RPC handlers, and the `GET /_sky/sub` SSE
/// endpoint — while the frontend keeps `subscriptions` verbatim and leaks no
/// server effect. Both projects must build. (docs/skyspa/auto-split.md §16.)
#[test]
fn wires_server_to_client_push_when_the_app_uses_publish_and_subscribe_topic() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            push_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on the push fixture"
    );

    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();

    // --- Backend push wiring: shared broker + interpret + the SSE endpoint. ---
    assert!(
        back.contains("SpaFfi_.kernel \"Spa_newBroker\"") && back.contains("spaBroker ="),
        "backend must construct the shared broker CAF:\n{back}"
    );
    assert!(
        back.contains("SpaFfi_.kernel \"Spa_interpretPublish\""),
        "backend must wire the Cmd-publish interpreter"
    );
    assert!(
        back.contains("spaInterpretPublish spaBroker cmd"),
        "the RPC handler must feed its returned Cmd to the broker (not discard it):\n{back}"
    );
    assert!(
        back.contains("SpaServer_.api \"GET /_sky/sub\" subHandler")
            && back.contains("SpaFfi_.kernel \"Spa_streamTopic\""),
        "backend must mount the SSE push endpoint:\n{back}"
    );
    // --- The RPC is a cookie-session route with the origin guard, not an
    // API route (Server.api is CSRF-exempt with no other check). ---
    assert!(
        back.contains("SpaServer_.rpc \"POST /_rpc/Increment\" incrementHandler")
            && !back.contains("SpaServer_.api \"POST /_rpc/"),
        "every /_rpc/<Msg> must be a Server.rpc route:\n{back}"
    );
    // --- `/_sky/sub` authorises the topic against the app's own
    // `subscriptions` (a hand-authored entry: the top-level name). ---
    assert!(
        back.contains("SpaFfi_.kernel \"Spa_subAllowsTopic\"")
            && back
                .contains("if spaSubAllowsTopic_ (subscriptions (spaSubModel_ req)) topic_ then")
            && back.contains("spaSubModel_ req_ =")
            && back.contains("SpaServer_.withStatus 403"),
        "the SSE endpoint must stream only topics the app's subscriptions name:\n{back}"
    );

    // --- Frontend keeps the subscription verbatim; no server effect leaks. ---
    assert!(
        front.contains("Sub.subscribeTopic \"count\" GotCount"),
        "frontend must keep `subscriptions` (the EventSource client wires it):\n{front}"
    );
    for needle in ["File.", "saveCount", "Db.", "System.", "Cmd.publish"] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`"
        );
    }
    // The server branch still routes through the RPC boundary.
    assert!(
        front.contains("SpaLib_.rpc") && front.contains("/_rpc/Increment"),
        "frontend must call the RPC boundary for the Increment server branch"
    );

    // --- Both build (Go-gated). Backend native, frontend wasm. ---
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(backend_build.success(), "push backend must build natively");
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend produces sky-out/app"
    );

    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(frontend_build.success(), "push frontend must build to wasm");
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Regression for issue #195. A branch whose ONLY server contact is an EXPLICIT
/// `Spa.postJson` / `Spa.getJson` (over a user-provided codec) is a CLIENT branch
/// — the explicit RPC IS the boundary, not a server effect to lift into a
/// synthesized whole-model RPC. Before the fix, `spa_partition` followed
/// `Std.Spa.postJson` into its internal `Http.*` and marked `AddItem` SERVER;
/// because `AddItem` returns the whole model opaquely (`setUi (…) model`), the
/// synthesized RPC request carried EVERY Model field, including the record-alias
/// field `data : Data` — which no codec could wire, so `sky spa-split` failed with
/// `branch \`AddItem\`, field \`data\`: no codec for a field of type \`any\``.
///
/// The fix classifies `Std.Spa`'s client-boundary helpers as CLIENT (pure leaves
/// in the taint graph), so every branch stays client, no `<Msg>Req`/`<Msg>Resp`
/// is synthesized, and the `Spa.postJson` call is copied verbatim into the wasm
/// frontend. The generated static-only backend still builds (it copies none of
/// the app's TEA decls, which reference the client-only `Std.Spa` framework).
#[test]
fn explicit_spa_rpc_branch_stays_client_not_a_synthesized_model_rpc() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let output = Command::new(SKY)
        .args([
            "spa-split",
            explicit_rpc_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        output.status.success(),
        "sky spa-split must SUCCEED on an explicit-RPC client (issue #195), got:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The exact #195 symptom must be gone.
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !combined.contains("no codec for a field of type"),
        "the spurious whole-model codec error must not appear:\n{combined}"
    );
    // The split report classifies AddItem CLIENT (local), with NO server branches.
    assert!(
        combined.contains("server branches (→ RPC): (none)"),
        "an explicit-RPC client must have NO server branches:\n{combined}"
    );

    // The frontend keeps the explicit `Spa.postJson` with the user's own codec —
    // it is NOT rewritten into a synthesized `Spa.postJson … "/_rpc/AddItem" …`.
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    // Compared with whitespace collapsed: the fixture is `sky fmt` clean, so the
    // call is laid out one argument per line.
    let front_flat = front.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        front_flat.contains("Spa.postJson newItemCodec itemListCodec \"/api/items\""),
        "frontend must keep the author's explicit Spa.postJson verbatim"
    );
    assert!(
        !front.contains("/_rpc/AddItem"),
        "AddItem must NOT be rewritten into a synthesized RPC"
    );

    // Nothing anywhere synthesized an `AddItemReq` / `AddItemResp` wire record.
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    for (name, text) in [
        ("shared", &shared),
        ("backend", &back),
        ("frontend", &front),
    ] {
        assert!(
            !text.contains("AddItemReq") && !text.contains("AddItemResp"),
            "no synthesized AddItemReq/AddItemResp wire record should exist in {name}"
        );
        assert!(
            !text.contains("/_rpc/"),
            "no /_rpc endpoint should be generated for a client-only app ({name})"
        );
    }

    // The real proof: both trees BUILD (backend native, frontend wasm). Gated on
    // the Go toolchain, exactly like the other build-leg tests here.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "explicit-RPC static-only backend must build"
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "explicit-RPC frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend stages a hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// BUG-1 (headline). `sky build --target web:app` on a Std.App `App.app`
/// (Std.Ui `Element`-view) app that configures itself through `App.withConfig
/// (App.WebConfig { App.webDefaults | port = … })` MUST succeed end-to-end.
///
/// The App→Spa synthesis chooses whether to wrap the user's `view` in
/// `Ui.layout []` (Element → Html) by detecting the view family. The old guard
/// was `src.contains("App.web")`, which ALSO matched the `App.webDefaults`
/// opts helper that a NORMAL `App.app` web app uses — so the app was
/// misclassified as an `App.web` (Std.Html) app, the wrap was skipped, and the
/// synthesised `Spa.config` failed to type-check with `Html Msg vs Element Msg`.
/// The fix detects the `App.web` BUILDER at a call boundary (not the
/// `App.webDefaults`/`App.webConfig` idents, and not inside `--` comments).
#[test]
fn web_app_target_wraps_ui_element_view_despite_webdefaults() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&web_config_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The exact pre-fix symptom must be gone — regardless of the Go toolchain,
    // because it is a type error the synthesis produced BEFORE any `go build`.
    assert!(
        !log.contains("Html Msg` vs `Element Msg") && !log.contains("Html Msg vs Element Msg"),
        "BUG-1: the Html/Element mismatch must be gone (App.webDefaults must not be read as App.web):\n{log}"
    );
    // The synthesised entry must wrap the Element view in `Ui.layout []` (not
    // pass it through as an already-Html view). This is the direct proof and
    // needs no Go toolchain.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    assert!(
        synth.contains("Ui.layout [] (view model_)"),
        "BUG-1: the Element view must be wrapped in `Ui.layout []`:\n{synth}"
    );
    // Synthesis + the split's type-check passed (this line prints only after
    // `generate` type-checks clean).
    assert!(
        log.contains("client/server split"),
        "the split must run (synthesis + type-check passed):\n{log}"
    );

    // Full end-to-end proof (Go-gated): the whole `--target web:app` build
    // produces the native backend + the wasm frontend.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "BUG-1: --target web:app must build end-to-end:\n{log}"
    );
    assert!(
        proj.join(".skyapp/web-app/.split/backend/sky-out/app")
            .is_file(),
        "backend binary must be built:\n{log}"
    );
    assert!(
        dist_has_wasm(&proj.join(".skyapp/web-app/.split/frontend/dist")),
        "frontend wasm must be staged:\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

/// BUG-2. A `|> App.withX` builder step the synthesis does NOT carry into the
/// derived Spa entry must be reported by name, never dropped silently. Runs
/// during synthesis, so no Go toolchain is needed.
///
/// SSR-P0 update: `withHead` is now CARRIED (it becomes `|> Spa.withHead` in the
/// synthesised entry — the SSR per-route `<head>` channel), so it must NOT be in
/// the dropped list any more. A genuinely server-only builder (`withGuard`) is
/// added here to keep the never-drop-silently invariant under test.
#[test]
fn web_app_synthesis_warns_about_dropped_builder_steps() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let main_sky = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Sub as Sub
import Std.Cmd as Cmd
import Std.Ui as Ui exposing (Element)
import Std.Html as Html exposing (Html)


type alias Model =
    { count : Int }


type Msg
    = Noop


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Noop ->
            ( model, Cmd.none )


view : Model -> Element Msg
view _ =
    Ui.text "hi"


pageHead : Model -> List (Html Msg)
pageHead _ =
    [ Html.node "title" [] [ Html.text "My App" ] ]


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = subscriptions
        }
        |> App.withNotFound ()
        |> App.withHead pageHead
        |> App.withOnKey (\_ -> Noop)


main : Task Error ()
main =
    App.run app
"#;
    let proj = scratch_std_app("withheaddrop", main_sky);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        log.contains("NOT carried") || log.contains("not carried"),
        "BUG-2: a dropped builder step must be reported, not dropped silently:\n{log}"
    );
    // The dropped LIST (the segment after `client entry: `) must name the
    // genuinely-uncarried `withOnKey` (terminal-only). `withRoutes`/`withNotFound`/
    // `withHead`/`withOnNavigate`/`withRequest`/`withGuard` are all CARRIED, so
    // although they may appear in the warning's explanatory prose, they must NOT be
    // in the dropped list.
    let dropped_list = log
        .split("client entry: ")
        .nth(1)
        .and_then(|s| s.split('.').next())
        .unwrap_or("")
        .to_string();
    assert!(
        dropped_list.contains("withOnKey"),
        "BUG-2: `App.withOnKey` (terminal-only) must be named in the dropped list, got `{dropped_list}`:\n{log}"
    );
    assert!(
        !dropped_list.contains("withHead"),
        "SSR-P0: `App.withHead` is now carried into the Spa entry and must NOT be in the dropped list `{dropped_list}`:\n{log}"
    );
    assert!(
        !dropped_list.contains("withNotFound"),
        "withNotFound is carried into the Spa entry and must not be in the dropped list `{dropped_list}`"
    );
    // Fix 5: withGuard is carried (enforced server-side) — must NOT be dropped.
    assert!(
        !dropped_list.contains("withGuard"),
        "Fix 5: `App.withGuard` is now carried (enforced server-side) and must NOT be in the dropped list `{dropped_list}`:\n{log}"
    );

    // A `sky doc` command runs the SAME synthesis only to ANALYSE the app (it
    // stages the Spa split read-only), so it must NOT print the build-time
    // dropped-builder warning — a doc/spec generator is not a build. Same
    // fixture (it drops `withOnKey`), via the diagram staging path.
    let doc = Command::new(SKY)
        .args([
            "doc",
            "--diagram",
            "journey",
            "--target",
            "web:app",
            "--format",
            "md",
        ])
        .current_dir(&proj)
        .output()
        .expect("run sky doc --diagram journey");
    let doc_log = format!(
        "{}{}",
        String::from_utf8_lossy(&doc.stdout),
        String::from_utf8_lossy(&doc.stderr)
    );
    assert!(
        !doc_log.contains("NOT carried") && !doc_log.contains("not carried"),
        "a read-only `sky doc --diagram` must NOT emit the Spa-build dropped-builder warning:\n{doc_log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

/// SSR-P0. `App.withHead` is CARRIED through the App→Spa synthesis into a
/// `|> Spa.withHead` step (the SSR per-route `<head>` channel, design §4.3 /
/// §7-P0). The argument may be a `sky fmt`-wrapped MULTI-LINE lambda; the
/// line-based `extract_app_fields` must gather the whole lambda by bracket
/// balancing, not truncate it to its first physical line (§7-P0(c)). This proves
/// the multi-line capture + the carry, and that the drop-warning no longer names
/// `withHead`. Synthesis-only assertions need no Go toolchain.
#[test]
fn web_app_carries_multiline_withhead_into_spa_entry() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let main_sky = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Sub as Sub
import Std.Cmd as Cmd
import Std.Ui as Ui exposing (Element)
import Std.Live.Head as Head


type alias Model =
    { title : String }


type Msg
    = Noop


init : () -> ( Model, Cmd Msg )
init _ =
    ( { title = "Home" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Noop ->
            ( model, Cmd.none )


view : Model -> Element Msg
view _ =
    Ui.text "hi"


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = subscriptions
        }
        |> App.withNotFound ()
        |> App.withHead
            (\m ->
                [ Head.title ("SSR-HEAD-MARKER: " ++ m.title)
                , Head.meta "description" "a spa ssr page"
                ]
            )


main : Task Error ()
main =
    App.run app
"#;
    let proj = scratch_std_app("multilinehead", main_sky);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The synthesised entry must carry the head as a `Spa.withHead` builder step
    // AND contain the FULL multi-line lambda body — not a first-line truncation.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    assert!(
        synth.contains("Spa.withHead"),
        "SSR-P0: the synthesised entry must carry `withHead` as `Spa.withHead`:\n{synth}"
    );
    assert!(
        synth.contains("SSR-HEAD-MARKER") && synth.contains("Head.meta") && synth.contains("description"),
        "SSR-P0: the FULL multi-line withHead lambda must be captured (all lines), not truncated:\n{synth}"
    );

    // The drop-warning, if any fired, must NOT name withHead (it is carried).
    if let Some(after) = log.split("client entry: ").nth(1) {
        let dropped_list = after.split('.').next().unwrap_or("");
        assert!(
            !dropped_list.contains("withHead"),
            "SSR-P0: withHead is carried and must not appear in the dropped list `{dropped_list}`:\n{log}"
        );
    }

    // Synthesis + the split's type-check passed (only prints after `generate`
    // type-checks the derived entry clean — so `Spa.withHead pageHead` is well
    // typed against the new `Std.Spa.withHead` signature).
    assert!(
        log.contains("client/server split"),
        "SSR-P0: the split must run (synthesis + type-check of the head-carrying entry passed):\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

fn web_withhead_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-web-withhead")
}

fn web_head_server_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-web-head-server")
}

fn web_view_server_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-web-view-server")
}

/// The client-builder invariant, CARRY leg. A real-app shape — `App.web { view =
/// View.view } |> App.withHead View.head` with `view`/`head` factored into a
/// sibling `View` module, both PURE — synthesises `spaView_`/`spaHead_` wrappers.
/// Because neither reaches a server effect, BOTH must be carried into the frontend
/// entry (defined AND referenced), and the wasm client must build. Regression for
/// the shop-app dangle: the split kept `view = spaView_` / `|> Spa.withHead
/// spaHead_` in the client `main` but dropped their definitions -> `E1001
/// Undefined name: spaView_` / `spaHead_`. This fixture proves the carry works for
/// a pure sibling-module view/head (the guard that the drop leg below is precise).
#[test]
fn web_app_carries_sibling_module_view_and_head_into_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&web_withhead_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");

    // Every `spa*_` the client chain references must be DEFINED — no dangling ref.
    assert!(
        front.contains("spaView_ model_ ="),
        "CARRY: the pure `spaView_` must be DEFINED in the frontend entry:\n{front}"
    );
    assert!(
        front.contains("spaHead_ model_ ="),
        "CARRY: the pure `spaHead_` must be DEFINED in the frontend entry:\n{front}"
    );
    assert!(
        front.contains("view = spaView_"),
        "CARRY: the client `Spa.config` must still reference `spaView_`:\n{front}"
    );
    assert!(
        front.contains("|> Spa.withHead spaHead_"),
        "CARRY: a PURE head must keep its `Spa.withHead spaHead_` step (not be dropped):\n{front}"
    );
    assert!(
        !log.contains("Undefined name: spaView_") && !log.contains("Undefined name: spaHead_"),
        "CARRY: no dangling `spaView_`/`spaHead_` reference in the client build:\n{log}"
    );

    // Go-gated: the FRONTEND (wasm) must build — not just the backend.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "CARRY: --target web:app must build end-to-end:\n{log}"
    );
    assert!(
        dist_has_wasm(&proj.join(".skyapp/web-app/.split/frontend/dist")),
        "CARRY: the frontend wasm must be staged:\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

/// The client-builder invariant, DROP leg. `view` is pure but `head` reaches
/// `Config.siteUrl` — an environment read (`System.getenvOr`) — so `head` is
/// server-only: it cannot run in the wasm client, but the SSR backend still
/// renders it. The split must DROP the optional `|> Spa.withHead spaHead_` step
/// from the client chain (never leave a dangling `spaHead_`), while still carrying
/// the pure `spaView_`. Pre-fix this failed with `E1001 Undefined name:
/// spaHead_`. Reproduces the shop-app `spaHead_` half exactly.
#[test]
fn web_app_drops_server_tainted_head_from_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&web_head_server_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");

    // The pure view is carried; the server-tainted head is dropped WHOLE — both
    // its definition AND its builder-chain reference — so no dangling name.
    assert!(
        front.contains("spaView_ model_ =") && front.contains("view = spaView_"),
        "DROP: the pure `spaView_` must still be carried:\n{front}"
    );
    assert!(
        !front.contains("spaHead_"),
        "DROP: the server-tainted `spaHead_` must be absent from the client entry (def AND reference):\n{front}"
    );
    assert!(
        !front.contains("Spa.withHead"),
        "DROP: the `|> Spa.withHead spaHead_` step must be stripped from the client chain:\n{front}"
    );
    assert!(
        !log.contains("Undefined name: spaHead_"),
        "DROP: the pre-fix dangling `spaHead_` E1001 must be gone:\n{log}"
    );
    // The BACKEND keeps the head (it renders it server-side at SSR).
    assert!(
        back.contains("spaHead_"),
        "DROP: the backend must keep `spaHead_` for SSR head rendering:\n{back}"
    );

    // Go-gated: the FRONTEND (wasm) must now build.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "DROP: --target web:app must build after the server-tainted head is dropped:\n{log}"
    );
    assert!(
        dist_has_wasm(&proj.join(".skyapp/web-app/.split/frontend/dist")),
        "DROP: the frontend wasm must be staged:\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

/// The client-builder invariant, MANDATORY-VIEW leg. `view` itself reaches
/// `Config.siteUrl` — an environment read — so the mandatory `view = spaView_`
/// field cannot be dropped. The split must FAIL with a clear, actionable
/// diagnostic (the client view must be pure), NEVER a bare `E1001 Undefined name:
/// spaView_`. Reproduces the shop-app `spaView_` half, which is why the real
/// app's frontend cannot build until its view stops reading env. Synthesis-level —
/// no Go toolchain needed (the failure is before any `go build`).
#[test]
fn web_app_rejects_server_tainted_view_with_a_clear_diagnostic() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&web_view_server_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        !output.status.success(),
        "a server-tainted view must fail the build:\n{log}"
    );
    // The confusing pre-fix symptom must be gone.
    assert!(
        !log.contains("Undefined name: spaView_"),
        "DIAGNOSTIC: the bare `E1001 Undefined name: spaView_` must be replaced by a clear message:\n{log}"
    );
    // The new message must name the taint AND tell the user what to do.
    assert!(
        log.contains("client SPA `view` is server-tainted"),
        "DIAGNOSTIC: the failure must name the server-tainted client view:\n{log}"
    );
    assert!(
        log.contains("must be PURE") && log.contains("embed the value in the Model"),
        "DIAGNOSTIC: the failure must be actionable (make the view pure; pass config through the Model):\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

fn ssr_app_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-app")
}

/// SSR-P1. A `Std.App` app with ≥1 SERVER branch (a `File` effect) auto-splits
/// into a backend that carries `view`/`init`, and `gen_backend` must emit an SSR
/// `GET /{$}` route that server-renders the root's first paint (design §4.1) —
/// the SEO enabler that replaces the empty `#app` static shell with real,
/// crawlable HTML + a per-route `<head>`.
///
/// Two layers of proof:
///  - synthesis: `App.withHead` is carried into a NAMED `spaHead_` binding (so it
///    reaches the backend, where the SSR route calls it — an inline lambda would
///    live only in the dropped `main`);
///  - emission: the backend source carries the `ssrHandler` + the `GET /{$}`
///    route (registered AHEAD of `Server.static`) that renders
///    `spaSsrRenderBody (spaView_ …)` with the `spaHead_` head, and the whole
///    split type-checks (`generate` type-checks the emitted backend — a malformed
///    SSR route would fail HERE, before any Go).
/// The Go-gated leg proves the whole thing builds end-to-end. The SERVED HTML
/// (body inside a `data-sky-ssr` `#app` + the `<head>`) is asserted by the Go
/// runtime tests (spa_ssr_notjs_test.go / spa_ssr_test.go); the browser hydration
/// leg is manual (a wasm/browser attach cannot run here).
#[test]
fn spa_ssr_app_emits_a_server_render_route_for_the_root() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_app_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Synthesis carried `withHead` into a NAMED binding referenced by the config.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    assert!(
        synth.contains("spaHead_ model_") && synth.contains("|> Spa.withHead spaHead_"),
        "SSR-P1: withHead must be a NAMED `spaHead_` binding (reaches the backend), \
         referenced by the config:\n{synth}"
    );

    // The split ran → the emitted backend (incl. the SSR route) TYPE-CHECKED.
    assert!(
        log.contains("client/server split") || log.contains("Built Std.App entry"),
        "SSR-P1: the split must run (the emitted backend SSR route type-checked):\n{log}"
    );

    // The backend carries the SSR route, ahead of the static route.
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    // P3 renamed the handler's rendered model to `resolved` (the per-route,
    // optionally data-settled model). This fixture is route-less with a
    // `Cmd.none` init, so `resolved` folds to the pure init model (chrome-only) —
    // the SSR route + render kernels are still exactly what P1 asserted.
    for needle in [
        "ssrHandler",
        "spaPageRoute_ \"/{$}\" ssrHandler",
        "spaSsrPage",
        "spaSsrRenderBody (spaView_ resolved)",
        "spaSsrRenderHead spaHead_ resolved",
        "spaSsrWasmNameBuilt spaBuiltWasmName_ \"../frontend/dist\"",
    ] {
        assert!(
            backend.contains(needle),
            "SSR-P1: the generated backend must carry the SSR route piece `{needle}`:\n{backend}"
        );
    }
    // v0.29.1: a page is a CSRF-checked GET (`Spa_pageRoute`), never an api
    // route. `Server.api "GET …"` skipped the CSRF middleware, so the page got
    // no `__sky_csrf` form field, and a form submitted before hydration ended
    // on a 403 JSON page. The kernel also answers a native POST with 303.
    assert!(
        backend.contains("spaPageRoute_ =\n    SpaFfi_.kernel \"Spa_pageRoute\""),
        "the backend must alias the page-route kernel:\n{backend}"
    );
    assert!(
        !backend
            .lines()
            .any(|l| l.contains("Server.api \"GET") && l.contains("ssrHandler")),
        "no SSR page may be mounted with Server.api (it skips CSRF):\n{backend}"
    );
    // v0.25.20: the build gives the backend the frontend's wasm name, so the SSR
    // page names it without reading ../frontend/dist at run time. Since
    // v0.27.9 the name is linked into the backend's small `skybuildinfo`
    // package (rt.SetSpaBuiltWasmName), not written into its Sky source: the
    // backend's `main` stays the same when the frontend changes, and the
    // backend leg can build while the frontend leg builds.
    let dist = proj.join(".skyapp/web-app/.split/frontend/dist");
    let wasm = std::fs::read_dir(&dist)
        .expect("frontend dist")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.starts_with("main.") && n.ends_with(".wasm"))
        .expect("a main.<hash>.wasm in the dist");
    assert!(
        backend.contains("spaBuiltWasmName_ =\n    \"\""),
        "the backend's Sky source keeps its empty wasm-name binding:\n{backend}"
    );
    let stamp_pkg = std::fs::read_to_string(
        proj.join(".skyapp/web-app/.split/backend/sky-out/skybuildinfo/skybuildinfo.go"),
    )
    .unwrap_or_default();
    assert!(
        stamp_pkg.contains(&format!("rt.SetSpaBuiltWasmName(\"{wasm}\")")),
        "the build must link the dist's {wasm} into the backend:\n{stamp_pkg}\n{log}"
    );
    // The SSR route must be registered BEFORE the static fallthrough so asset
    // GETs (main.<hash>.wasm, wasm_exec.js) still reach the file server. This
    // app has no routes, so (F8) the catch-all answers an unknown path with the
    // server render of `/`, sent with 404.
    let ssr_at = backend.find("spaPageRoute_ \"/{$}\" ssrHandler");
    let static_at =
        backend.find("SpaServer_.staticNotFound \"/\" \"../frontend/dist\" spaRoutelessNotFound_");
    assert!(
        backend.contains("spaRoutelessNotFound_ req =\n    ssrHandler req\n        |> SpaTask_.map (SpaServer_.withStatus 404)"),
        "F8: a route-less app's unknown path is the server render with 404:\n{backend}"
    );
    assert!(
        ssr_at.is_some() && static_at.is_some() && ssr_at < static_at,
        "SSR-P1: the SSR route must precede the static route:\n{backend}"
    );
    // P3 fail-closed: this fixture's `init` is `Cmd.none` (its `File.writeFile`
    // lives in a `Persist` branch, NOT in `init`) AND it has no `withOnNavigate`,
    // so there is no GET-safe read to settle → NO data-resolve settle is emitted,
    // and the route renders the pure model. `Spa_ssrSettle` must be absent. (No
    // `withRoutes` either, so the pure model is `model0` directly, not a `routed`
    // binding — fix 2 emits the route-resolve binding only when routes exist.)
    assert!(
        !backend.contains("spaSsrSettle") && backend.contains("resolved =\n            model0"),
        "SSR-P3 fail-closed: a `Cmd.none` init must NOT get a data-resolve settle:\n{backend}"
    );

    // Full end-to-end proof (Go-gated): the whole thing builds — a broken kernel
    // reference (`Spa_ssr*`) would fail the backend `go build` here.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "SSR-P1: --target web:app must build end-to-end:\n{log}"
    );
    assert!(
        proj.join(".skyapp/web-app/.split/backend/sky-out/app")
            .is_file(),
        "backend binary must be built:\n{log}"
    );
    assert!(
        dist_has_wasm(&proj.join(".skyapp/web-app/.split/frontend/dist")),
        "frontend wasm must be staged:\n{log}"
    );
    // The served page names the linked wasm with no dist in reach: run the
    // backend binary from a directory with no ../frontend/dist.
    let away = proj.join("away").join("slot");
    std::fs::create_dir_all(&away).unwrap();
    std::fs::copy(
        proj.join(".skyapp/web-app/.split/backend/sky-out/app"),
        away.join("app"),
    )
    .unwrap();
    let port = free_port();
    let log_path = away.join("server.log");
    let server = ChildGroup::spawn(
        Command::new(away.join("app"))
            .current_dir(&away)
            .env("PORT", port.to_string())
            .stdout(std::fs::File::create(&log_path).unwrap())
            .stderr(std::process::Stdio::null()),
    )
    .unwrap();
    assert!(
        wait_for_spa_backend(&log_path, 120),
        "the backend did not start:\n{}",
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );
    let jar = away.join("jar");
    let page = curl_get_jar(port, "/", &jar);
    assert!(
        page.contains(&format!("/{wasm}")),
        "the SSR page must load {wasm} without a dist:\n{page}"
    );
    drop(server);

    let _ = std::fs::remove_dir_all(&proj);
}

/// S2 + N3 + N4 (v0.27.9 build-speed review). One SSR web:app, built with
/// the legs forced in parallel (`SKY_BUILD_PARALLEL=1`, whatever the memory
/// plan says), so the backend builds while the frontend builds and links the
/// wasm name it is handed:
///   * S2: two builds of the same source with a different commit and built-at
///     give a byte-identical wasm with the same hashed name (the client links
///     a constant stamp), while the server's `/_sky/buildinfo` reports the new
///     commit;
///   * N4: after a change to the app, the rebuild links the NEW wasm name in
///     place of the old one;
///   * N3: the backend built on its own (`cd .split/backend && sky build`)
///     keeps the name its last build linked.
#[ignore = "heavy: three web:app builds; nightly + release gate-app via --ignored; per-commit legs: project build_stamp the_client_stamp_is_the_same_for_every_commit + build a_backend_built_alone_keeps_its_linked_wasm_name + spa_wasm_handoff::tests"]
#[test]
fn spa_ssr_wasm_name_is_content_derived_and_relinked_on_change() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_app_fixture_dir(), &proj);
    let split = proj.join(".skyapp/web-app/.split");
    let build = |commit: &str, epoch: &str| -> String {
        let out = Command::new(SKY)
            .args([
                "build",
                "--target",
                "web:app",
                "--no-precompress",
                "src/Main.sky",
            ])
            .current_dir(&proj)
            .env("SKY_BUILD_PARALLEL", "1")
            .env_remove("SKY_BUILD_SERIAL")
            .env("SKY_BUILD_COMMIT", commit)
            .env("SKY_BUILD_EPOCH", epoch)
            .output()
            .expect("run sky build --target web:app");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "the build failed:\n{log}");
        assert!(
            log.contains(
                "the SSR backend links the frontend's wasm name when the frontend is built"
            ),
            "the legs must run in parallel (forced):\n{log}"
        );
        log
    };
    let wasm = || -> (String, Vec<u8>) {
        let dist = split.join("frontend/dist");
        let name = std::fs::read_dir(&dist)
            .expect("frontend dist")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("main.") && n.ends_with(".wasm"))
            .expect("a main.<hash>.wasm in the dist");
        let bytes = std::fs::read(dist.join(&name)).unwrap();
        (name, bytes)
    };
    let linked = || -> String {
        std::fs::read_to_string(split.join("backend/sky-out/skybuildinfo/skybuildinfo.go"))
            .unwrap_or_default()
    };

    build("aaaaaaaaaaaa", "1700000000");
    let (name1, bytes1) = wasm();
    assert!(linked().contains(&format!("rt.SetSpaBuiltWasmName(\"{name1}\")")));

    // S2: another commit and built-at, same source.
    build("bbbbbbbbbbbb", "1800000000");
    let (name2, bytes2) = wasm();
    assert_eq!(
        name2, name1,
        "the wasm name must not change with the commit"
    );
    assert!(
        bytes2 == bytes1,
        "the wasm bytes must not change with the commit"
    );
    // The server keeps the real stamp.
    let port = free_port();
    let log_path = proj.join("server.log");
    let server = ChildGroup::spawn(
        Command::new(split.join("backend/sky-out/app"))
            .current_dir(split.join("backend"))
            .env("PORT", port.to_string())
            .stdout(std::fs::File::create(&log_path).unwrap())
            .stderr(std::process::Stdio::null()),
    )
    .unwrap();
    assert!(
        wait_for_spa_backend(&log_path, 120),
        "the backend did not start:\n{}",
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );
    let info = curl_get_jar(port, "/_sky/buildinfo", &proj.join("jar"));
    assert!(
        info.contains("bbbbbbbbbbbb"),
        "/_sky/buildinfo must carry the new commit:\n{info}"
    );
    drop(server);

    // N4: change the app; the rebuild links the new name over the old one.
    let main = proj.join("src/Main.sky");
    let src = std::fs::read_to_string(&main).unwrap();
    std::fs::write(
        &main,
        src.replace("Sky SSR fixture — n = ", "Sky SSR fixture (changed) — n = "),
    )
    .unwrap();
    build("bbbbbbbbbbbb", "1800000000");
    let (name3, _) = wasm();
    assert_ne!(name3, name1, "a changed frontend has a new wasm name");
    let stamp = linked();
    assert!(
        stamp.contains(&format!("rt.SetSpaBuiltWasmName(\"{name3}\")")),
        "the rebuild must link the new name {name3} (was {name1}):\n{stamp}"
    );

    // N3: the backend built on its own keeps the linked name.
    let out = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(split.join("backend"))
        .output()
        .expect("sky build in .split/backend");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        linked().contains(&format!("rt.SetSpaBuiltWasmName(\"{name3}\")")),
        "a backend built alone must keep {name3}:\n{}",
        linked()
    );

    let _ = std::fs::remove_dir_all(&proj);
}

fn ssr_p3_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-p3")
}

fn spa_guard_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-guard")
}

fn spa_onnav_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-onnav")
}

/// Fix 2. A routed content site whose PER-ROUTE data is loaded in `onNavigate`
/// (not in `init`, which is `Cmd.none`). The SSR settle must fire
/// `onNavigate page` for the resolved route and settle its GET-safe read, so a
/// direct GET of a deep route server-renders that route's REAL data — into the
/// body a crawler sees AND the embedded `#sky-model` the client boots from.
/// Before the fix the settle ran only `init`'s single (here empty) command, so a
/// deep route rendered a blank body: RED. After: the route's data is present.
///
/// Two layers of proof:
///   * emission (no Go): the backend `ssrHandler` fires `onNavigate` on the
///     resolved route, runs it through `update`, and settles that command;
///   * Go-gated e2e: `GET /a` carries "Alpha content", `GET /b` "Beta content",
///     each in the rendered body and the `#sky-model` blob; `GET /` (no per-route
///     data) carries an empty body — proving the data is per-route + server-resolved.
#[test]
#[cfg(unix)]
fn spa_ssr_settles_per_route_onnavigate_data() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_onnav_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-ssr-onnav fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Synthesis: onNavigate is carried onto the client config.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    assert!(
        synth.contains("|> Spa.withOnNavigate spaOnNavigate_"),
        "fix 2: onNavigate must be carried onto the client Spa config:\n{synth}"
    );

    // Emission: the SSR handler fires onNavigate on the resolved route and
    // settles its command (the per-route data load).
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    for needle in [
        "spaOnNavigate_ preNav_.page",
        "update navMsg_ preNav_",
        "spaSsrSettleFull navModel_ navCmd_ update",
    ] {
        assert!(
            backend.contains(needle),
            "fix 2: the SSR handler must fire + settle onNavigate — missing `{needle}`:\n{backend}"
        );
    }

    // ── Go-gated e2e: serve and assert REAL per-route data. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "fix 2: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    // Stage the per-route data the onNavigate reads settle.
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    std::fs::write(backend_dir.join("data/a.txt"), "Alpha content\n").unwrap();
    std::fs::write(backend_dir.join("data/b.txt"), "Beta content\n").unwrap();

    let port = 8977u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-ssr-onnav backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-ssr-onnav backend never reported listening on :{port}");
    }
    let a_body = curl_body_p(port, "/a");
    let b_body = curl_body_p(port, "/b");
    let home_body = curl_body_p(port, "/");
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    let a_body = a_body.expect("GET /a should return a body");
    let b_body = b_body.expect("GET /b should return a body");
    let home_body = home_body.expect("GET / should return a body");

    // /a carries the SERVER-RESOLVED per-route data (the onNavigate read settled),
    // both in the rendered body and the embedded #sky-model blob.
    assert!(
        a_body.contains("data-sky-ssr")
            && a_body.contains("Route A")
            && a_body.contains("Alpha content"),
        "fix 2: GET /a must carry the onNavigate-resolved data in the body:\n{a_body}"
    );
    let a_blob_start = a_body
        .find(r#"<script id="sky-model" type="application/json">"#)
        .expect("fix 2: the #sky-model blob must be present on /a");
    let a_blob = &a_body[a_blob_start..];
    let a_blob = &a_blob[..a_blob.find("</script>").expect("blob must close")];
    assert!(
        a_blob.contains(r#""page":"a""#) && a_blob.contains("Alpha content"),
        "fix 2: the /a #sky-model must carry the resolved page + body:\n{a_blob}"
    );
    // /b resolves to its OWN data.
    assert!(
        b_body.contains("Route B") && b_body.contains("Beta content"),
        "fix 2: GET /b must carry its own resolved data (not /a's):\n{b_body}"
    );
    // / has no per-route onNavigate data → empty body (proves per-route, not global).
    let home_app = {
        let s = home_body
            .find(r#"<div id="app""#)
            .expect("home #app must exist");
        let e = home_body
            .find(r#"<script id="sky-model""#)
            .unwrap_or(home_body.len());
        &home_body[s..e]
    };
    assert!(
        home_app.contains("Home page")
            && !home_app.contains("Alpha content")
            && !home_app.contains("Beta content"),
        "fix 2: GET / must render Home with no per-route data:\n{home_app}"
    );
}

/// Fix 5. `App.withGuard` / `App.withOnNavigate` / `App.withRequest` are CARRIED
/// through the App→Spa synthesis (never named in the drop warning), and the
/// per-Msg guard is enforced SERVER-side: the generated `POST /_rpc/<Msg>`
/// handler calls `spaGuard_ <msg> m` BEFORE `update`, answering 403 on `Err`
/// and never running the effect. This is the trusted authorisation point — the
/// wasm client is untrusted, so a client that skips its own guard still cannot
/// fire the effect.
///
/// Two layers of proof:
///   * synthesis + emission (no Go): the three builders reach named bindings;
///     the backend's `saveHandler` calls `spaGuard_` ahead of `update`.
///   * Go-gated e2e: a valid `POST /_rpc/Save` that the guard DENIES returns 403
///     and leaves the write target untouched (the effect never ran).
#[test]
#[cfg(unix)]
fn spa_guard_is_enforced_server_side_on_rpc() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_guard_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-guard fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Synthesis: the three builders are carried into NAMED bindings.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    for needle in [
        "\nspaGuard_ ",
        "spaOnNavigate_ =",
        "\nspaOnRequest_ ",
        "|> Spa.withOnNavigate spaOnNavigate_",
    ] {
        assert!(
            synth.contains(needle),
            "fix 5: the synthesised entry must carry `{needle}`:\n{synth}"
        );
    }
    // None of the three may appear in the drop warning's dropped LIST.
    let dropped_list = log
        .split("client entry: ")
        .nth(1)
        .and_then(|s| s.split('.').next())
        .unwrap_or("")
        .to_string();
    for banned in ["withGuard", "withOnNavigate", "withRequest"] {
        assert!(
            !dropped_list.contains(banned),
            "fix 5: `{banned}` is carried and must NOT be in the dropped list `{dropped_list}`:\n{log}"
        );
    }

    // Emission: the backend enforces the guard on the `/_rpc/Save` handler,
    // ahead of `update`, and has a `forbidden` (403) responder.
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    // The fixture declares `withRequest`, so the guard + update run against the
    // REQUEST-SEEDED model `mReq` (`spaOnRequest_ req m`), NOT the raw client
    // payload model `m`. This closes Judge finding 5: the wasm client can forge
    // any field of `m`, so a guard reading an identity / session field off the
    // payload would trust forged data; re-applying withRequest overwrites those
    // fields from the real request before the guard runs.
    assert!(
        backend.contains("case spaGuard_ (Save p.content) mReq of"),
        "fix 5: the guard must run against the request-seeded model mReq, not the forgeable payload m:\n{backend}"
    );
    assert!(
        backend.contains("SpaTask_.succeed (forbidden"),
        "fix 5: a denied guard must answer 403 (forbidden):\n{backend}"
    );
    let reseed_at = backend
        .find("spaOnRequest_ req m")
        .expect("fix 5: the /_rpc handler must re-apply withRequest server-side");
    let guard_at = backend
        .find("case spaGuard_ (Save p.content) mReq of")
        .expect("guard check present");
    let update_at =
        find_backend_update(&backend, "Save", "Save p.content", "mReq").expect("update present");
    assert!(
        reseed_at < guard_at && guard_at < update_at,
        "fix 5: the request re-seed must precede the guard, and the guard must precede the update:\n{backend}"
    );

    // ── Go-gated e2e: a denied Save returns 403 and never runs the write. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "fix 5: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    // Stage the write target with a known sentinel so we can prove it is UNCHANGED.
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    std::fs::write(backend_dir.join("data/out.txt"), "seed\n").unwrap();

    let port = 8974u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-guard backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-guard backend never reported listening on :{port}");
    }
    // A VALID request the page can send (the Save button, with the text the
    // user typed, a raw input), so the handler passes the run-time checks and
    // reaches the guard, not the 400 decode or unsent-Msg path. The guard
    // DENIES Save → 403.
    let mut tab = open_tab(&proj, port, "/");
    let a = tab.rpc("Save", r#"{"content":"pwned"}"#, &[]);
    let after = std::fs::read_to_string(backend_dir.join("data/out.txt")).unwrap_or_default();
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    let code = a.status;
    assert_eq!(
        code, 403,
        "fix 5: a guard-denied /_rpc/Save must return 403 (the trusted server-side enforcement)"
    );
    assert_eq!(
        after, "seed\n",
        "fix 5: the denied effect must NOT run — data/out.txt must be unchanged, was {after:?}"
    );
}

fn spa_writeset_roundtrip_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-writeset-roundtrip")
}

fn spa_sibling_rpcerror_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-sibling-rpcerror")
}

/// Bug #4 (all three layers): an App.app app whose TEA `update` lives in a
/// SIBLING module, whose `Save` arm calls a server kernel DIRECTLY, with
/// `App.withRpcError` declared.
///
///   * #4c — the sibling `update` module is routed for per-binding regeneration
///     even though it holds no tainted PROJECT binding (its `Save` arm calls
///     `File.writeFile` directly). Without it the module is classified pure and
///     copied verbatim, leaking `File.` into the wasm client and never adding the
///     `AppliedSave` RPC arm.
///   * #4b — the regenerated sibling `update`'s `AppliedSave (Err e)` arm routes
///     the failure through `spaRpcError_`; the synthesis puts that binding in the
///     entry, which the sibling cannot import (cycle), so the handler is copied
///     into the sibling frontend module.
///
/// Before the fix `sky build --target web:app` failed to compile the client
/// ("case does not cover AppliedSave", then "Undefined name: spaRpcError_").
#[test]
fn web_app_sibling_update_with_rpc_error_builds() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_sibling_rpcerror_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the sibling-rpcerror fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The sibling `Logic` module is REGENERATED in the frontend (bug #4c): its
    // `Save` arm becomes an RPC and the `AppliedSave` fold arm is present.
    let front_logic =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Logic.sky"))
            .expect("the regenerated frontend Logic module must exist");
    assert!(
        front_logic.contains("SpaLib_.rpc") && front_logic.contains("/_rpc/Save"),
        "bug #4c: the sibling `update`'s Save arm must become an RPC in the frontend:\n{front_logic}"
    );
    assert!(
        front_logic.contains("AppliedSave"),
        "bug #4c: the frontend sibling `update` must carry the AppliedSave fold arm:\n{front_logic}"
    );
    // The withRpcError handler is copied INTO the sibling so `spaRpcError_`
    // resolves there (bug #4b).
    assert!(
        front_logic.contains("spaRpcError_") && front_logic.contains("onRpcError"),
        "bug #4b: the withRpcError handler must be copied into the sibling frontend:\n{front_logic}"
    );
    assert!(
        front_logic.contains("update (spaRpcError_ e)"),
        "bug #4b: the sibling Err arm must route through spaRpcError_:\n{front_logic}"
    );
    // SECURITY: the server kernel must NOT leak into the wasm frontend.
    let front_tree = concat_sky_tree(&proj.join(".skyapp/web-app/.split/frontend"));
    assert!(
        !front_tree.contains("File."),
        "SECURITY: the server `File` kernel must not reach the wasm frontend:\n{front_tree}"
    );

    // Go-gated: the whole thing builds end to end.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "bug #4: --target web:app must build a sibling-update + withRpcError app end-to-end:\n{log}"
    );
    let app_bin = proj.join(".skyapp/web-app/.split/backend/sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    let _ = std::fs::remove_dir_all(&proj);
}

/// D1 (v0.30.0): a project with an unrelated `src/Main.sky` program and the
/// app in a second entry `src/Other.sky`. `sky build src/Other.sky --target
/// web:app` wrote the generated entry as `module Main` at `src/Main.sky`, then
/// copied the project's own `Main` over it, so the backend silently became the
/// `println` program. The generated entry now keeps `module Other` at
/// `src/Other.sky`, and the backend serves Other's app.
#[test]
#[cfg(unix)]
fn web_app_second_entry_builds_the_named_entry_not_the_project_main() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-second-entry"),
        &proj,
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Other.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app src/Other.sky");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let split = proj.join(".skyapp/web-app/.split");
    for half in ["backend", "frontend"] {
        let toml = std::fs::read_to_string(split.join(half).join("sky.toml"))
            .unwrap_or_else(|e| panic!("{half}/sky.toml: {e}\n{log}"));
        assert!(
            toml.contains("entry = \"src/Other.sky\""),
            "the generated {half} is built from the named entry:\n{toml}"
        );
        let entry = std::fs::read_to_string(split.join(half).join("src/Other.sky"))
            .unwrap_or_else(|e| panic!("{half}/src/Other.sky: {e}\n{log}"));
        assert!(
            entry.starts_with("module Other exposing"),
            "{half}:\n{entry}"
        );
        if let Ok(main) = std::fs::read_to_string(split.join(half).join("src/Main.sky")) {
            assert!(
                main.contains("I AM THE PROJECT MAIN"),
                "{half}/src/Main.sky may only be the project's own Main:\n{main}"
            );
        }
    }
    let front = std::fs::read_to_string(split.join("frontend/src/Other.sky")).unwrap();
    assert!(
        front.contains("OTHER APP"),
        "the client is Other's app:\n{front}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "the second entry must build:\n{log}"
    );
    let backend_dir = split.join("backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    let port = free_port();
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the second-entry backend");
    let ready = wait_for_spa_backend(&log_path, 120);
    let home = curl_body_p(port, "/");
    child.kill();
    let server_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        !server_log.contains("I AM THE PROJECT MAIN"),
        "the backend must not be the project's Main program:\n{server_log}"
    );
    assert!(
        ready,
        "the backend of Other's app must listen:\n{server_log}"
    );
    let home = home.expect("GET / must answer");
    assert!(
        home.contains(".wasm") || home.contains("OTHER APP"),
        "GET / must serve Other's client:\n{home}"
    );
}

/// A sibling module's own `update` that the app does NOT configure is an
/// ordinary binding. `Area.update` performs `fetchText ()`, a `File` read.
///
///   * `spa-sibling-area-update`: `Main` imports `Area` only for the type
///     `AreaMsg`. Before the fix the split skipped every def NAMED `update` in
///     every module, so the client copy of `Area` kept `update` but dropped its
///     server helper `fetchText`, and the frontend failed with `Undefined name:
///     fetchText`.
///   * `spa-sibling-area-update-delegate`: the entry's `ForArea sub` arm
///     delegates to `Area.update`; the arm becomes a server arm.
///
/// Both must build, and neither client copy may carry the server helper.
#[test]
fn web_app_unconfigured_sibling_update_is_tainted() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    for fixture in [
        "spa-sibling-area-update",
        "spa-sibling-area-update-delegate",
    ] {
        let proj = scratch();
        let _ = std::fs::remove_dir_all(&proj);
        copy_tree(
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(fixture),
            &proj,
        );
        let output = Command::new(SKY)
            .args(["build", "--target", "web:app", "src/Main.sky"])
            .current_dir(&proj)
            .output()
            .expect("run sky build --target web:app");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !log.contains("Undefined name"),
            "{fixture}: the client copy of Area must not keep `update` without its helper:\n{log}"
        );
        let front_tree = concat_sky_tree(&proj.join(".skyapp/web-app/.split/frontend"));
        for needle in ["fetchText", "File."] {
            assert!(
                !front_tree.contains(needle),
                "{fixture}: SECURITY: `{needle}` must not reach the wasm frontend:\n{front_tree}"
            );
        }
        if fixture.ends_with("-delegate") {
            let front_main =
                std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
                    .expect("the frontend Main module must exist");
            assert!(
                front_main.contains("/_rpc/ForArea"),
                "{fixture}: the delegating `ForArea` arm must become an RPC:\n{front_main}"
            );
        }
        if required(Need::Go, have_go()) {
            assert!(
                output.status.success(),
                "{fixture}: --target web:app must build end to end:\n{log}"
            );
            assert!(
                proj.join(".skyapp/web-app/.split/backend/sky-out/app")
                    .is_file(),
                "{fixture}: backend binary must be built:\n{log}"
            );
        }
        let _ = std::fs::remove_dir_all(&proj);
    }
}

/// Soundness regression for Sky.Spa auto-split bug #1 — the RPC request must
/// carry `reads union writes`, not the reads alone.
///
/// `Act` reads `counter` and writes `note` on the then-arm; the else-arm bumps
/// `counter` and PRESERVES `note`. The per-Msg response write-set is the union
/// `{counter, note}`. Before the fix the request carried only the read-set
/// `{counter}`, so a `note` the client held was NOT sent, the server rebuilt it
/// as the empty-Model default `""`, and the executed else-path returned that —
/// silently clobbering the client value.
///
/// This asserts BOTH legs: the generated wire shape (the shared `ActReq` and the
/// backend reconstruct both carry `note`, always-run) AND, Go-gated, the real
/// round-trip — POST a non-default `note`, and it must survive on the executed
/// else-path. A shape-only test is exactly what let this ship, so the e2e leg is
/// the one that matters.
#[test]
#[cfg(unix)]
fn spa_split_request_carries_a_preserved_write_field_round_trip() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_writeset_roundtrip_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-writeset-roundtrip fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // ── Always-run wire-shape leg. ──
    let shared = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/shared/Shared.sky"))
        .expect("generated shared module must exist");
    // The request type carries the PRESERVED write field `note`, not the read
    // `counter` alone. `Codec.field "note"` inside the request codec BODY (from
    // `actReqCodec =` to its `buildObject`) is the wire proof — sliced tightly so
    // it cannot match the response codec's own `note` field.
    let req_codec_body = shared
        .split_once("actReqCodec =")
        .and_then(|(_, rest)| rest.split_once("buildObject"))
        .map(|(body, _)| body)
        .unwrap_or("");
    assert!(
        req_codec_body.contains("SpaCodec_.field \"note\""),
        "bug #1: the request codec must carry the preserved write field `note` (read union write):\n{shared}"
    );

    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    // The server reconstruct threads `note` FROM THE REQUEST (`p.note`), not from
    // an empty-Model default.
    assert!(
        backend.contains("note = p.note"),
        "bug #1: the backend must reconstruct `note` from the request payload, not default it:\n{backend}"
    );

    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .expect("generated frontend entry must exist");
    assert!(
        frontend.contains("note = model.note"),
        "bug #1: the client must send its own `note` in the request:\n{frontend}"
    );

    // ── Go-gated e2e: the preserved field survives the real round-trip. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "bug #1: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();

    let port = 8977u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-writeset-roundtrip backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-writeset-roundtrip backend never reported listening on :{port}");
    }
    // `counter=3` takes the else-path (3 > 5 is false): bump `counter` to 4 and
    // PRESERVE `note`. The client sends a non-default `note` (typed in its text
    // field), which must ride the request and return unchanged. On the pre-fix
    // code the response held `"note":""` (rebuilt default). Only the server
    // writes `counter`: the page reaches 3 by pressing Act three times, each
    // answer tagging the new value (§30).
    let mut tab = open_tab(&proj, port, "/");
    for i in 0..3 {
        let a = tab.rpc("Act", &format!(r#"{{"counter":{i},"note":"keep"}}"#), &[]);
        assert_eq!(a.status, 200, "Act with counter {i}: {a:?}");
    }
    let a = tab.rpc("Act", r#"{"counter":3,"note":"keep"}"#, &[]);
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    let (code, body) = (a.status, a.body);
    assert_eq!(
        code, 200,
        "bug #1: a valid /_rpc/Act must return 200; body {body:?}"
    );
    assert!(
        body.contains("\"note\":\"keep\""),
        "bug #1: the preserved `note` must survive the round-trip (not the empty default), was {body:?}"
    );
    assert!(
        body.contains("\"counter\":4"),
        "bug #1: the else-path must have bumped counter to 4, was {body:?}"
    );
}

fn spa_same_shape_aliases_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-same-shape-aliases")
}

/// Two record aliases with the same field names (a user app). `TipForm` and
/// `PasteForm` are both `{ text : String }`; `FlagForm` and `ToggleForm` share
/// the field names `label` and `on`, but `on` is a `String` in one and a `Bool`
/// in the other. The solver expands a record alias to an un-named row, and the
/// split recovered the alias from the field NAMES alone, so a name set held by
/// two aliases was dropped and `sky check` failed with "no codec for an
/// anonymous record `{ text }`". Each Msg argument must take the codec of the
/// alias its constructor names, and the two different shapes must never be one.
#[test]
#[cfg(unix)]
fn spa_split_wires_two_aliases_with_the_same_field_names() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_same_shape_aliases_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-same-shape-aliases fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !log.contains("no codec for an anonymous record"),
        "a named alias that shares its field names with another alias must get a codec:\n{log}"
    );

    // ── Always-run wire-shape leg: each argument names its own alias. ──
    let shared = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/shared/Shared.sky"))
        .unwrap_or_else(|e| panic!("generated shared module must exist ({e}):\n{log}"));
    for alias in ["PasteForm", "FlagForm", "ToggleForm"] {
        assert!(
            shared.contains(&format!("type alias {alias} =")),
            "Shared must declare `{alias}`, the alias the Msg constructor names:\n{shared}"
        );
    }

    // ── Go-gated e2e: both pairs round-trip over /_rpc with their own types. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "--target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();

    let port = 8993u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-same-shape-aliases backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-same-shape-aliases backend never reported listening on :{port}");
    }
    let calls = [
        ("/_rpc/DoTip", r#"{"form":{"text":"a"}}"#, "\"tip:a\""),
        ("/_rpc/DoPaste", r#"{"paste":{"text":"b"}}"#, "\"paste:b\""),
        (
            "/_rpc/DoFlag",
            r#"{"flag":{"label":"x","on":"up"}}"#,
            "\"flag:x=up\"",
        ),
        (
            "/_rpc/DoToggle",
            r#"{"toggle":{"label":"y","on":true}}"#,
            "\"toggle:y=yes\"",
        ),
    ];
    // Each Msg is a form the page submits; one page sends them all.
    let mut tab = open_tab(&proj, port, "/");
    let mut results = Vec::new();
    for (path, body, _) in &calls {
        let a = tab.rpc(path, body, &[]);
        results.push(Some((a.status, a.body)));
    }
    // A value of the wrong field type is refused: `on` is a Bool for DoToggle.
    let a = tab.rpc("DoToggle", r#"{"toggle":{"label":"y","on":"up"}}"#, &[]);
    let wrong = Some((a.status, a.body));
    child.kill();
    let server_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);

    for ((path, body, want), got) in calls.iter().zip(results) {
        let (code, resp) = got.unwrap_or_else(|| panic!("POST {path} should return"));
        assert_eq!(
            code, 200,
            "POST {path} {body} must return 200; body {resp:?}\n{server_log}"
        );
        assert!(
            resp.contains(want),
            "POST {path} {body} must answer {want}; was {resp:?}"
        );
    }
    let (code, resp) = wrong.expect("POST /_rpc/DoToggle with a String `on` should return");
    assert_ne!(
        code, 200,
        "a String where ToggleForm has a Bool must be refused, not read as FlagForm; body {resp:?}"
    );
}

fn spa_deeplink_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-deeplink")
}

/// Wait until the generated Sky.Spa backend logs its `Sky server listening` line
/// (the auto-split backend is a `Sky.Http.Server`, not a Sky.Live one, so its
/// ready line differs from `wait_for_listening`'s). Returns true once seen.
fn wait_for_spa_backend(log_path: &std::path::Path, tries: u32) -> bool {
    use std::io::Read as _;
    for _ in 0..tries {
        if let Ok(mut f) = std::fs::File::open(log_path) {
            let mut buf = String::new();
            if f.read_to_string(&mut buf).is_ok() && buf.contains("Sky server listening") {
                return true;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    false
}

/// SSR-P3 (design §4.1 + §4.2). A ROUTED `Std.App` app whose `init` reads real
/// data via a curated GET-safe kernel (`File.readFile`) must:
///
///   * synthesise NAMED `spaRoutes_` / `spaNotFound_` bindings (so the route
///     table reaches the backend, mirroring `spaHead_`);
///   * per-route emit `GET /{$}` + `GET /items` (each a more-specific mux entry
///     than `Server.static "/"`, so asset GETs still fall through) all pointing
///     at an `ssrHandler` that resolves the request path (Spa_ssrResolveModel);
///   * data-resolve: because `init`'s command is GET-safe, emit `Spa_ssrSettle`
///     and render `resolved` (not the pure init model);
///   * (Go-gated e2e) serve REAL per-route content: `GET /items` carries the
///     resolved item list a crawler sees; `GET /` carries the Home content and
///     NOT the items — proving per-route + data-resolved SSR end to end.
#[test]
#[cfg(unix)]
fn spa_ssr_p3_resolves_real_per_route_data_for_a_get_safe_init() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_p3_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the SSR-P3 fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Synthesis: named route + notFound bindings reach the backend.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    assert!(
        synth.contains("spaRoutes_ =") && synth.contains("|> Spa.withRoutes spaRoutes_"),
        "SSR-P3: routes must be a NAMED `spaRoutes_` binding referenced by the config:\n{synth}"
    );
    assert!(
        synth.contains("spaNotFound_ =") && synth.contains("|> Spa.withNotFound spaNotFound_"),
        "SSR-P3: notFound must be a NAMED `spaNotFound_` binding:\n{synth}"
    );

    // The split ran → the emitted backend (per-route + settle) TYPE-CHECKED.
    assert!(
        log.contains("client/server split") || log.contains("Built Std.App entry"),
        "SSR-P3: the split must run (the emitted backend type-checked):\n{log}"
    );

    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    for needle in [
        // per-route resolver + registrations
        "spaSsrResolveModel spaRoutes_ spaNotFound_ model0 req.path",
        "spaPageRoute_ \"/{$}\" ssrHandler",
        "spaPageRoute_ \"/items\" ssrHandler",
        // data-resolved settle (init IS get-safe)
        "spaSsrSettleFull routed cmd0 update",
        "( initSettled_, initDone_ ) =\n            spaSsrSettleFull routed cmd0 update",
    ] {
        assert!(
            backend.contains(needle),
            "SSR-P3: the generated backend must carry `{needle}`:\n{backend}"
        );
    }
    // Per-route SSR routes must precede the static fallthrough. Fix 6: the
    // catch-all is `Server.staticNotFound … ssrHandler`, so a cold unmatched path
    // SSRs the NotFound page instead of a bare file-server 404.
    let items_at = backend.find("spaPageRoute_ \"/items\" ssrHandler");
    let static_at = backend.find("SpaServer_.staticNotFound \"/\" \"../frontend/dist\" ssrHandler");
    assert!(
        items_at.is_some() && static_at.is_some() && items_at < static_at,
        "SSR-P3: per-route SSR routes must precede the static NotFound fallback:\n{backend}"
    );

    // ── Go-gated e2e: run the backend, curl each route, assert REAL per-route
    // content. The backend reads `data/items.json` relative to its cwd, so run it
    // from the backend dir with the data file staged there. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "SSR-P3: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    // Stage the data the settle reads (init: File.readFile "data/items.json").
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    std::fs::copy(
        proj.join("data/items.json"),
        backend_dir.join("data/items.json"),
    )
    .unwrap();

    let port = 8973u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled SSR-P3 backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let mut buf = String::new();
        use std::io::Read as _;
        let _ = std::fs::File::open(&log_path).and_then(|mut f| f.read_to_string(&mut buf));
        let _ = std::fs::remove_dir_all(&proj);
        panic!("SSR-P3 backend never reported listening on :{port}\nlog:\n{buf}");
    }
    let items_body = curl_body_p(port, "/items");
    let home_body = curl_body_p(port, "/");
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    let items_body = items_body.expect("GET /items should return a body");
    let home_body = home_body.expect("GET / should return a body");
    // /items carries the RESOLVED, crawlable data + the SSR marker.
    assert!(
        items_body.contains("data-sky-ssr")
            && items_body.contains("Item list:")
            && items_body.contains("Alpha Widget")
            && items_body.contains("Beta Gadget")
            && items_body.contains("Gamma Gizmo"),
        "SSR-P3: GET /items must carry the SERVER-RESOLVED item list (crawlable), \
         not a loading state. Body was:\n{items_body}"
    );
    // The embedded #sky-model blob (design §4.5) carries the RESOLVED model as
    // JSON — the route's page + the settled items — so the client can boot from
    // it. It must be present and decode to the resolved data.
    let blob_start = items_body
        .find(r#"<script id="sky-model" type="application/json">"#)
        .expect("SSR-P3: the #sky-model blob must be present");
    let blob = &items_body[blob_start..];
    let blob = &blob[..blob.find("</script>").expect("blob must close")];
    assert!(
        blob.contains(r#""page":"Items""#)
            && blob.contains("Alpha Widget")
            && blob.contains("Gamma Gizmo"),
        "SSR-P3: the #sky-model blob must decode to the RESOLVED model \
         (page=Items + the settled items). Blob was:\n{blob}"
    );
    // / renders its OWN (Home) VIEW — "Welcome home", and NOT the Items view's
    // "Item list:" header — proving per-route BODY rendering. (The embedded model
    // blob DOES carry the settled items for every route, which is correct: the
    // data is resolved once and the Home *view* simply does not display it.) So
    // assert on the rendered body region, not the whole document.
    let home_app = {
        let s = home_body
            .find(r#"<div id="app""#)
            .expect("home #app must exist");
        let e = home_body
            .find(r#"<script id="sky-model""#)
            .unwrap_or(home_body.len());
        &home_body[s..e]
    };
    assert!(
        home_app.contains("Welcome home") && !home_app.contains("Item list:"),
        "SSR-P3: GET / must render Home's own view, not the Items view:\n{home_app}"
    );
}

/// Fix 1 (cold deep-link is dark). A cold two-segment URL (`/blog/<slug>`) served
/// by the SSR backend must reference its assets by ROOT-ABSOLUTE URL, so the
/// browser fetches `/wasm_exec.js` + `/main.<hash>.wasm` at ANY route depth. With
/// a bare relative `wasm_exec.js`, a `/blog/<slug>` document resolves it to
/// `/blog/wasm_exec.js` (404 → text/html → "Go is not defined") and the wasm
/// never boots. The Go-gated leg serves the real backend and confirms the SSR
/// document's asset URLs are root-absolute AND that `/wasm_exec.js` is a 200
/// JavaScript asset.
#[test]
#[cfg(unix)]
fn spa_deep_link_ssr_references_root_absolute_assets() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_deeplink_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the deep-link fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The two-segment param route reaches the SSR handler (a more-specific mux
    // entry than the static catch-all).
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    assert!(
        backend.contains("spaPageRoute_ \"/blog/:slug\" ssrHandler"),
        "the /blog/:slug route must be a per-route SSR GET:\n{backend}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "deep-link fixture must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");

    let port = 8974u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled deep-link backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("deep-link backend never reported listening on :{port}");
    }
    let deep_body = curl_body_p(port, "/blog/hello");
    let asset = curl_status_ctype(port, "/wasm_exec.js");
    child.kill();

    let deep_body = deep_body.expect("GET /blog/hello should return a body");
    // The cold deep-link SSRs the Post route (crawlable) with the SSR marker.
    assert!(
        deep_body.contains("data-sky-ssr") && deep_body.contains("hello"),
        "GET /blog/hello must SSR the Post route (marker + slug). Body was:\n{deep_body}"
    );
    // Assets are ROOT-ABSOLUTE — correct at this two-segment depth.
    assert!(
        deep_body.contains(r#"<script src="/wasm_exec.js">"#),
        "the deep-link document must load /wasm_exec.js (root-absolute):\n{deep_body}"
    );
    assert!(
        !deep_body.contains(r#"<script src="wasm_exec.js">"#),
        "the deep-link document must NOT reference a bare relative wasm_exec.js:\n{deep_body}"
    );
    assert!(
        deep_body.contains(r#"data-wasm="/main."#) && deep_body.contains(".wasm\"></script>"),
        "the deep-link document must name the wasm by root-absolute URL:\n{deep_body}"
    );
    // Strict CSP: the loader is the same-origin file /spa-boot.<hash>.js, and the
    // document carries no inline executable script.
    assert!(
        deep_body.contains(r#"<script src="/spa-boot."#),
        "the deep-link document must boot through /spa-boot.<hash>.js:\n{deep_body}"
    );
    for tag in deep_body.split("<script").skip(1) {
        let open = tag.split('>').next().unwrap_or("");
        assert!(
            open.contains("src=") || open.contains("application/json"),
            "the deep-link document carries an inline executable <script{open}>"
        );
    }

    // /wasm_exec.js is a REAL asset served by the static mount: 200 + JavaScript.
    let (code, ctype) = asset.expect("GET /wasm_exec.js should answer");
    let _ = std::fs::remove_dir_all(&proj);
    assert_eq!(code, 200, "/wasm_exec.js must be 200, got {code} ({ctype})");
    assert!(
        ctype.contains("javascript"),
        "/wasm_exec.js must be served as JavaScript, got Content-Type {ctype}"
    );
}

/// Fix 6 (unknown deep path does not SSR the NotFound page). A cold load of an
/// unknown path used to match no mux pattern and fall through to `Server.static`,
/// returning a bare file-server 404. With the SPA NotFound fallback the catch-all
/// is `Server.staticNotFound … ssrHandler`, so an unmatched app path boots the
/// shell and SSRs the NotFound page (`data-sky-ssr` + the NotFound view) exactly
/// as a known route would, while a request that maps to a REAL asset still serves
/// the file. RED before the fix (a plain `Server.static` catch-all → 404).
/// v0.27.9: the NotFound page is sent with 404 (the page body, booting the
/// client), and declared routes stay 200; RED before (200 for every path).
#[test]
#[cfg(unix)]
fn spa_unknown_deep_path_ssrs_the_not_found_page() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_deeplink_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the deep-link fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Backend-source: the static catch-all is the SPA NotFound fallback, NOT a
    // bare `Server.static` (which would 404 unmatched paths).
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    assert!(
        backend.contains("SpaServer_.staticNotFound \"/\" \"../frontend/dist\" ssrHandler"),
        "the static catch-all must be the SPA NotFound fallback:\n{backend}"
    );
    assert!(
        !backend.contains("SpaServer_.static \"/\" \"../frontend/dist\""),
        "an SSR+routed app must NOT emit a bare Server.static catch-all:\n{backend}"
    );
    assert!(
        backend.contains("SpaServer_.withStatus ssrStatus_ <| SpaServer_.html"),
        "a routed SSR page must carry its route status (404 for NotFound):\n{backend}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "deep-link fixture must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");

    let port = 8975u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled deep-link backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("deep-link backend never reported listening on :{port}");
    }
    let unknown_status = curl_status_ctype(port, "/some/unknown/deep/path");
    let unknown_body = curl_body_p(port, "/some/unknown/deep/path");
    let root_status = curl_status_ctype(port, "/");
    let post_status = curl_status_ctype(port, "/blog/hello-world");
    let asset = curl_status_ctype(port, "/wasm_exec.js");
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    // An unmatched deep path SSRs the NotFound page, sent with 404 (v0.27.9;
    // it was a soft 200 before), not a bare file-server 404.
    let (code, ctype) = unknown_status.expect("GET unknown path should answer");
    assert_eq!(
        code, 404,
        "unmatched path must SSR NotFound with 404, got {code} ({ctype})"
    );
    // Declared routes stay 200.
    for (path, st) in [("/", root_status), ("/blog/hello-world", post_status)] {
        let (c, t) = st.unwrap_or_else(|| panic!("GET {path} should answer"));
        assert_eq!(c, 200, "declared route {path} must stay 200, got {c} ({t})");
    }
    assert!(
        ctype.starts_with("text/html"),
        "the NotFound SSR must be text/html, got {ctype}"
    );
    let unknown_body = unknown_body.expect("GET unknown path should return a body");
    assert!(
        unknown_body.contains("data-sky-ssr")
            && unknown_body.contains("No such page here")
            && unknown_body.contains(r#"<script src="/wasm_exec.js">"#),
        "the unmatched path must SSR the NotFound page inside the shell:\n{unknown_body}"
    );
    assert!(
        !unknown_body.contains("404 page not found"),
        "the bare file-server 404 must be suppressed:\n{unknown_body}"
    );

    // A REAL asset is NOT shadowed by the fallback: still 200 JavaScript.
    let (acode, actype) = asset.expect("GET /wasm_exec.js should answer");
    assert_eq!(
        acode, 200,
        "/wasm_exec.js must still be 200, got {acode} ({actype})"
    );
    assert!(
        actype.contains("javascript"),
        "/wasm_exec.js must serve as JavaScript, got {actype}"
    );
}

/// SSR-P3 fail-closed (design §4.2). An `init` whose command is NOT a curated
/// GET-safe read — here `Time.now` (non-deterministic) — must NOT get a
/// data-resolve settle: the allowlist scan errs toward chrome-only. Per-route
/// resolution still works; only the settle is withheld, so the route renders the
/// pure init model (exactly P1). This is the "a GET must never run a
/// non-deterministic effect / mutate" boundary.
#[test]
fn spa_ssr_p3_fail_closed_when_init_is_not_get_safe() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let main_sky = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.Time as Time
import Std.App as App
import Std.Ui as Ui exposing (Element)


type Page
    = Home
    | Stamp


type alias Model =
    { page : Page, stamp : Int }


type Msg
    = Load
    | Got (Result Error Int)


init : () -> ( Model, Cmd Msg )
init () =
    ( { page = Home, stamp = 0 }, Cmd.perform (Time.now ()) Got )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Load ->
            ( model, Cmd.perform (Time.now ()) Got )

        Got (Ok t) ->
            ( { model | stamp = t }, Cmd.none )

        Got (Err _) ->
            ( { model | stamp = 0 }, Cmd.none )


view : Model -> Element Msg
view model =
    case model.page of
        Home ->
            Ui.column [] [ Ui.text "home" ]

        Stamp ->
            Ui.column [] [ Ui.text ("stamp " ++ String.fromInt model.stamp) ]


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = subscriptions
        }
        |> App.withRoutes [ App.route "/" Home, App.route "/stamp" Stamp ]
        |> App.withNotFound Home


main =
    App.run app
"#;
    let proj = scratch_std_app("ssr-failclosed", main_sky);
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the fail-closed fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|_| panic!("generated backend must exist:\n{log}"));

    // Per-route resolution STILL happens (routes are unaffected by the allowlist).
    assert!(
        backend.contains("spaSsrResolveModel spaRoutes_ spaNotFound_ model0 req.path")
            && backend.contains("spaPageRoute_ \"/stamp\" ssrHandler"),
        "SSR-P3 fail-closed: per-route SSR must still be emitted:\n{backend}"
    );
    // …but NO data-resolve settle for a Time.now init (fail-closed → chrome-only).
    assert!(
        !backend.contains("spaSsrSettle") && backend.contains("resolved =\n            routed"),
        "SSR-P3 fail-closed: a non-deterministic (Time.now) init must NOT get a \
         data-resolve settle — it must render the pure init model:\n{backend}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

fn ssr_db_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-db")
}

fn ssr_nested_record_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-nested-record")
}

fn ssr_union_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-union")
}

/// SSR hydration of a DATA-CARRYING UNION model field (the union sibling of
/// `spa_ssr_nested_record_...`). For the client `Codec.auto` to decode the union
/// from the SSR embed (`{"tag":"Ready","v0":3}`), the emitted frontend Go must
/// BOTH pin the field to the nominal `Main_Status` (not an erased `any`) AND
/// register `Main_Status`'s variants (so `BuildAdtFromWire` can reconstruct
/// them). This guards the union hydration path against a silent reset-to-init.
#[test]
fn spa_ssr_union_field_pins_and_registers_variants_so_hydration_is_lossless() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_union_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the SSR union fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Always-run: the decoder derives from an annotated `spaModelBlank_` binding.
    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated frontend entry must exist:\n{log}"));
    let frontend_code = strip_line_comments(&frontend);
    assert!(
        frontend_code.contains("spaModelBlank_ :")
            && frontend_code.contains("SpaCodec_.fromJson (SpaCodec_.auto spaModelBlank_)"),
        "SSR union: the decoder must derive `Codec.auto` from the annotated blank:\n{frontend}"
    );

    // Go-gated: the emitted frontend Go must pin the union field to the nominal
    // `Main_Status` AND register its variants (the two things the union decode
    // needs).
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "SSR union: --target web:app must build end-to-end:\n{log}"
    );
    let fe_go =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/sky-out/main.go"))
            .unwrap_or_default();
    if !fe_go.is_empty() {
        assert!(
            fe_go.contains("Status Main_Status"),
            "SSR union: the emitted frontend model must pin `status` to the nominal \
             `Main_Status` union, not an erased `any`:\n(model struct not found as expected)"
        );
        assert!(
            fe_go.contains("RegisterAdtVariant(\"main.Main_Status\", \"Ready\""),
            "SSR union: the frontend Go must register the union's data-carrying \
             variants so `BuildAdtFromWire` can reconstruct them on decode; a \
             missing registration is a silent hydration reset"
        );
    }

    let _ = std::fs::remove_dir_all(&proj);
}

fn ssr_sibling_db_init_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-sibling-db-init")
}

/// GAP-2 (sibling-module init strip). The `db`-CAF SSR client-leg, but with
/// `init` factored into the SIBLING module `Boot` (the sky-lang.org shape),
/// resolved through the import graph — not the entry source. Before the fix the
/// frontend init-command strip read the ENTRY only, so the sibling `Boot.init`
/// was copied VERBATIM into the wasm frontend with its `Cmd.perform (Db.query db
/// …)`, leaving `Undefined name: db` + the server-only `Db.query` kernel. The fix
/// strips the sibling's init to `Cmd.none` in its frontend copy, drops the
/// dangling `Conn` (backend-only) + `Std.Db` (server-only) imports, and still
/// emits + wires the client model decoder from the sibling init's pure model.
#[test]
fn spa_ssr_sibling_db_init_is_stripped_in_the_frontend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_sibling_db_init_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the sibling-db-init fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // ── The crux: the FRONTEND copy of the SIBLING `Boot` module is stripped to
    // `Cmd.none` and carries no `db` / `Db.*` / backend-only-module reference.
    // Holds without a Go toolchain (the `.sky` is generated before any go build). ──
    let boot = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Boot.sky"))
        .unwrap_or_else(|_| panic!("generated frontend Boot.sky must exist:\n{log}"));
    let boot_code = strip_line_comments(&boot);
    assert!(
        boot_code.contains("SpaCmd_.none"),
        "GAP-2: the sibling `Boot.init` must be stripped to `Cmd.none`:\n{boot}"
    );
    assert!(
        !references_word_test(&boot_code, "db"),
        "GAP-2: the frontend `Boot` must NOT reference the `db` CAF:\n{boot}"
    );
    for needle in ["Db.query", "import Std.Db", "import Conn"] {
        assert!(
            !boot_code.contains(needle),
            "GAP-2: the frontend `Boot` must NOT contain `{needle}`:\n{boot}"
        );
    }

    // The model DECODER is still emitted + wired (derived from the SIBLING init's
    // pure model), so the client boots from `#sky-model` — symmetric with the
    // backend embed.
    let fe_main =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated frontend Main.sky must exist:\n{log}"));
    let fe_main_code = strip_line_comments(&fe_main);
    assert!(
        fe_main_code.contains("spaModelDecoder_ jsonStr_ =")
            && fe_main_code.contains("SpaCodec_.fromJson (SpaCodec_.auto")
            && fe_main_code.contains("|> SpaLib_.withModelDecoder spaModelDecoder_")
            && fe_main_code.contains("import Std.Codec"),
        "GAP-2: the frontend must emit + wire a model decoder for the sibling init:\n{fe_main}"
    );

    // ── The BACKEND keeps the `db` CAF (in `Conn`) + settles the read. ──
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Conn.sky"))
        .unwrap_or_else(|_| panic!("generated backend Conn.sky must exist:\n{log}"));
    assert!(
        backend.contains("db =") && backend.contains("Db.open"),
        "GAP-2: the `db` CAF must remain in the BACKEND `Conn` module:\n{backend}"
    );
    let backend_main =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated backend Main.sky must exist:\n{log}"));
    assert!(
        backend_main.contains("spaSsrSettleFull routed cmd0 update"),
        "GAP-2: the sibling init must be resolved GET-safe → a data-resolve settle:\n{backend_main}"
    );

    // ── Go-gated e2e: the whole thing builds; the wasm frontend links with no
    // `Db_*` kernel. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "GAP-2: --target web:app must build end-to-end:\n{log}"
    );
    let fe_go =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/sky-out/main.go"))
            .unwrap_or_default();
    if !fe_go.is_empty() {
        assert!(
            !fe_go.contains("Db_query") && !fe_go.contains("Db_open"),
            "GAP-2: the emitted wasm frontend Go must contain no Db_* kernel"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

fn mixed_routes_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-mixed-routes")
}

/// GAP-1 (mixed page + `App.api` routes) + GAP-2 together — the full sky-lang.org
/// shape. `withRoutes (Routes.routes ++ apiRoutes)` mixes page routes (sibling
/// `Routes`) with server `App.api` endpoints (`apiRoutes`, its handlers reaching
/// server effects), and `init` is a sibling db-read. Before the fix the
/// synthesised client `spaRoutes_` referenced the server-tainted `apiRoutes` the
/// split drops → the client entry failed to compile (`Undefined name:
/// spaRoutes_`). The fix partitions `withRoutes`: page routes drive the client
/// `spaRoutes_`, the api endpoints become a BACKEND-only `spaApiRoutes_` the
/// server mounts via `App.apiServerRoute`.
#[test]
fn splits_mixed_page_and_api_routes() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&mixed_routes_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the mixed-routes fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // ── GAP-1 client leg: the synthesised client `spaRoutes_` carries ONLY the
    // page routes; it does NOT reference the server `apiRoutes` binding (which the
    // split drops) nor any api handler. Holds without a Go toolchain. ──
    let fe_main =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated frontend Main.sky must exist:\n{log}"));
    let fe_code = strip_line_comments(&fe_main);
    // The client router also learns every `App.api` path as a server route, so
    // a link to one is a full navigation and never a client page match.
    assert!(
        fe_code.contains("|> Spa.withRoutes (spaRoutes_ ++ [")
            && fe_code.contains("Spa.serverRoute \"GET /items.json\"")
            && fe_code.contains("Spa.serverRoute \"GET /healthz\"")
            && fe_code.contains("spaRoutes_ ="),
        "GAP-1: the frontend must define the page-only `spaRoutes_` and wire it with \
         every App.api path as a server route:\n{fe_main}"
    );
    for needle in [
        "apiRoutes",
        "spaApiRoutes_",
        "handleItemsApi",
        "handleHealthz",
    ] {
        assert!(
            !references_word_test(&fe_code, needle),
            "GAP-1: the client `spaRoutes_`/entry must NOT reference the api binding `{needle}`:\n{fe_main}"
        );
    }

    // ── GAP-1 backend leg: the api endpoints are mounted BACKEND-ONLY, via
    // `App.apiServerRoute spaApiRoutes_`, and `spaApiRoutes_` carries the api
    // route source. ──
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|_| panic!("generated backend Main.sky must exist:\n{log}"));
    assert!(
        backend.contains("spaApiRoutes_ =")
            && backend.contains("++ SpaList_.concatMap SpaApp_.apiServerRoute spaApiRoutes_"),
        "GAP-1: the backend must mount the api routes via `App.apiServerRoute spaApiRoutes_`:\n{backend}"
    );
    // The api handlers survive into the backend (they run there).
    assert!(
        backend.contains("handleItemsApi") && backend.contains("handleHealthz"),
        "GAP-1: the api handlers must remain in the BACKEND tree:\n{backend}"
    );

    // ── GAP-1 page routes still SSR, ahead of the static NotFound fallback. ──
    let items_at = backend.find("spaPageRoute_ \"/items\" ssrHandler");
    let static_at = backend.find("SpaServer_.staticNotFound \"/\" \"../frontend/dist\" ssrHandler");
    assert!(
        items_at.is_some() && static_at.is_some() && items_at < static_at,
        "GAP-1: page routes must SSR ahead of the static NotFound fallback:\n{backend}"
    );

    // ── GAP-2 within the mixed app: the sibling `Boot.init` is stripped. ──
    let boot = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Boot.sky"))
        .unwrap_or_else(|_| panic!("generated frontend Boot.sky must exist:\n{log}"));
    let boot_code = strip_line_comments(&boot);
    assert!(
        boot_code.contains("SpaCmd_.none")
            && !references_word_test(&boot_code, "db")
            && !boot_code.contains("Db.query"),
        "GAP-2: the sibling `Boot.init` must be stripped to `Cmd.none` in the frontend:\n{boot}"
    );

    // ── Go-gated e2e: the whole `--target web:app` build succeeds and the wasm
    // frontend links with no `Db_*` kernel. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "GAP-1: --target web:app must build end-to-end:\n{log}"
    );
    let dist = proj.join(".skyapp/web-app/.split/frontend/dist");
    assert!(
        dist_has_wasm(&dist),
        "GAP-1: the wasm frontend must build to a content-hashed main.<hash>.wasm:\n{log}"
    );
    let fe_go =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/sky-out/main.go"))
            .unwrap_or_default();
    if !fe_go.is_empty() {
        assert!(
            !fe_go.contains("Db_query"),
            "GAP-2: the emitted wasm frontend Go must contain no Db_query kernel"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

fn dup_route_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-ssr-dup-route")
}

/// FINDING A. A path that is BOTH an `App.route` PAGE route (`/admin/login`) AND
/// an `App.api "GET /admin/login"` server endpoint (the sky-lang.org OAuth-entry
/// shape). The App→Spa synthesis mounts the page route as a per-route SSR
/// `spaPageRoute_ "/admin/login" ssrHandler` (a GET) AND the api endpoint via
/// `App.apiServerRoute spaApiRoutes_`; both register `GET /admin/login` on Go's
/// mux, which PANICS at boot on the duplicate pattern (`http.ServeMux`),
/// crash-looping the backend. The api endpoint must WIN — the SSR page mount for
/// the same METHOD+PATH is suppressed — so the backend boots. (The Live build
/// tolerates the mix via its single `/` dispatcher, so this is split-only.)
#[test]
#[cfg(unix)]
fn mixed_page_and_get_api_route_on_same_path_does_not_double_register() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&dup_route_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the dup-route fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let backend_raw =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated backend Main.sky must exist:\n{log}"));
    // Strip `--` comments: the fixture's own doc comment is copied verbatim into
    // the backend and mentions the page mount of `/admin/login` in
    // prose — a `.contains` on the raw source would match THAT, not a real
    // registration. Assert against the code only.
    let backend = strip_line_comments(&backend_raw);

    // ── The api endpoints are mounted (the api handler is the winner). ──
    assert!(
        backend.contains("spaApiRoutes_ =")
            && backend.contains("++ SpaList_.concatMap SpaApp_.apiServerRoute spaApiRoutes_"),
        "FINDING A: the api endpoints must still mount via `App.apiServerRoute`:\n{backend}"
    );

    // ── The colliding page's SSR GET mount is SUPPRESSED — the mux registers
    // `GET /admin/login` exactly once (from the api side), so the backend boots.
    // Before the fix the SSR block ALSO emitted this line → duplicate → panic. ──
    assert!(
        !backend.contains("spaPageRoute_ \"/admin/login\" ssrHandler"),
        "FINDING A: the SSR page mount for `/admin/login` must be suppressed \
         (it collides with `App.api \"GET /admin/login\"`), else the mux \
         double-registers and boot-panics:\n{backend}"
    );

    // ── Non-colliding page routes STILL SSR-mount (the dedupe is scoped to the
    // exact method+path collision, not a blanket suppression). ──
    assert!(
        backend.contains("spaPageRoute_ \"/items\" ssrHandler")
            && backend.contains("spaPageRoute_ \"/{$}\" ssrHandler"),
        "FINDING A: non-colliding page routes must keep their SSR GET mounts:\n{backend}"
    );

    // ── Go-gated real proof: the built backend BOOTS without a
    // duplicate-pattern panic (the actual failure this fixes). ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "FINDING A: --target web:app must build end-to-end:\n{log}"
    );
    let app_bin = proj.join(".skyapp/web-app/.split/backend/sky-out/app");
    assert!(app_bin.is_file(), "backend binary must exist:\n{log}");

    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let boot_log = backend_dir.join("boot.log");
    let logf = std::fs::File::create(&boot_log).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", "8973")
            .stdout(logf.try_clone().unwrap())
            .stderr(logf),
    )
    .expect("spawn the split backend");
    // Give the mux setup (where the duplicate-pattern panic fires, before the
    // listen loop) time to run, then check the process is still alive.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let status = child.child().try_wait().expect("poll the backend process");
    // v0.29.1: a native form POST to a page answers 303 to the same URL, but
    // `/items` also has `App.api "POST /items"`, which keeps its POST.
    let form_post = |path: &str| {
        raw_http(
            8973,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:8973\r\n\
                 Content-Type: application/x-www-form-urlencoded\r\n\
                 Content-Length: 5\r\nConnection: close\r\n\r\nq=one"
            ),
        )
    };
    let items_post = form_post("/items");
    let page_post = form_post("/?from=form");
    let mut boot = String::new();
    use std::io::Read as _;
    let _ = std::fs::File::open(&boot_log).and_then(|mut f| f.read_to_string(&mut boot));
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        items_post.starts_with("HTTP/1.1 200") && items_post.contains("items-posted:q=one"),
        "an App.api POST on a page path keeps its POST:\n{items_post}\nboot log:\n{boot}"
    );
    assert!(
        page_post.starts_with("HTTP/1.1 303")
            && page_post.contains("\r\nLocation: /?from=form\r\n"),
        "a native form POST to a page answers 303 to the same URL:\n{page_post}\nboot log:\n{boot}"
    );

    assert!(
        status.is_none(),
        "FINDING A: the split backend must BOOT, not exit at mux setup with a \
         duplicate-registration panic. It exited early ({status:?}); boot log:\n{boot}"
    );
    assert!(
        !boot.contains("multiple registrations") && !boot.contains("panic:"),
        "FINDING A: the backend logged a mux/panic error at boot:\n{boot}"
    );
}

/// Send one raw HTTP/1.1 request to 127.0.0.1:`port` and return the whole
/// answer (status line, headers, body). An empty string when the server does
/// not answer.
fn raw_http(port: u16, request: &str) -> String {
    use std::io::{Read as _, Write as _};
    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return String::new();
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    if stream.write_all(request.as_bytes()).is_err() {
        return String::new();
    }
    let mut out = String::new();
    let _ = stream.read_to_string(&mut out);
    out
}

fn static_assets_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-static-assets")
}

/// FINDING C. A `Std.App` web app that DECLARES a served static-file dir
/// (`static = "brand"`, mounted at `staticUrl = "/brand"`) with a real asset at
/// `brand/screenshots/spa-web.png`. The Live runtime mounts that dir; the split
/// backend serves only `frontend/dist`, so before the fix every `/brand/…` asset
/// 404'd under `--target web:app`. The split must copy the declared dir into
/// `frontend/dist/brand/` (at the mount prefix, structure preserved) so the
/// generated backend's `Server.static "/" "../frontend/dist"` serves it. The
/// dir is written by the split GENERATOR (before any build), so this holds
/// without a Go toolchain.
#[test]
fn declared_static_dir_is_propagated_into_the_frontend_dist() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&static_assets_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the static-assets fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The declared static dir lands in the frontend dist at the mount prefix,
    // structure preserved — so the backend serves `/brand/screenshots/spa-web.png`
    // same-origin. Written by the generator, so it holds even without Go.
    let asset = proj.join(".skyapp/web-app/.split/frontend/dist/brand/screenshots/spa-web.png");
    assert!(
        asset.is_file(),
        "FINDING C: the declared static dir must be copied into the frontend \
         dist at its mount prefix (expected {} — split log:\n{log})",
        asset.display()
    );
    // Byte-identical to the source asset (a real copy, not a stub).
    let want =
        std::fs::read(static_assets_fixture_dir().join("brand/screenshots/spa-web.png")).unwrap();
    let got = std::fs::read(&asset).unwrap();
    assert_eq!(
        got, want,
        "FINDING C: the propagated asset must be byte-identical to the source"
    );
    // Directory structure is preserved (the top-level asset too).
    assert!(
        proj.join(".skyapp/web-app/.split/frontend/dist/brand/logo.png")
            .is_file(),
        "FINDING C: nested + top-level assets under the static dir must be copied"
    );

    // TRANSPARENT RUNTIME-UPLOAD CARRY. The Live runtime serves its static dir
    // from disk at request time, so a file WRITTEN at runtime under that dir
    // (`File.writeFile "brand/…"`) is served immediately. The build-time dist
    // copy above cannot hold a runtime write. So the generated backend must ALSO
    // emit a LIVE `Server.static "/brand" "brand"` mount (the dir relative to the
    // backend cwd, where its runtime writes land), registered BEFORE the `/`
    // catch-all, and the committed seed assets must be staged into `backend/brand`
    // so seed + runtime uploads serve from one place. Written by the generator,
    // so this holds without a Go toolchain.
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("the generated backend source must exist");
    // Anchor inside the route block: the module doc comment copied to the top of
    // the backend mentions `Server.static "/" "../frontend/dist"`, so a naive
    // whole-file find would match the comment, not the route.
    let listen = back
        .find("SpaServer_.listen")
        .expect("backend must have Server.listen");
    let routes = &back[listen..];
    let live = routes
        .find("SpaServer_.static \"/brand\" \"brand\"")
        .unwrap_or_else(|| {
            panic!(
                "the backend must emit a LIVE static mount for runtime uploads \
             (Server.static \"/brand\" \"brand\") — split log:\n{log}"
            )
        });
    let catch_all = routes
        .find("\"../frontend/dist\"")
        .expect("the backend must still serve the dist catch-all");
    assert!(
        live < catch_all,
        "the live static mount must be registered BEFORE the dist catch-all \
         (Go 1.22 mux longest-prefix), else asset GETs would not reach it"
    );
    // Committed seed assets are staged into backend/<dir> — the live dir the mount
    // serves and the cwd-relative dir the app's runtime writes land in.
    assert!(
        proj.join(".skyapp/web-app/.split/backend/brand/screenshots/spa-web.png")
            .is_file(),
        "FINDING C: committed seed assets must be staged into backend/<dir> so \
         the live mount serves them alongside runtime uploads"
    );

    // ── Go-gated e2e: the whole `--target web:app` build succeeds and the wasm
    // frontend is staged ALONGSIDE the propagated static dir (stage_web_bundle
    // must not clobber it). ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "FINDING C: --target web:app must build end-to-end:\n{log}"
    );
    let dist = proj.join(".skyapp/web-app/.split/frontend/dist");
    assert!(
        dist_has_wasm(&dist),
        "FINDING C: the wasm frontend must build to a content-hashed main.<hash>.wasm:\n{log}"
    );
    assert!(
        dist.join("brand/screenshots/spa-web.png").is_file(),
        "FINDING C: the propagated static asset must survive the frontend build \
         (stage_web_bundle must not wipe dist/):\n{log}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

fn have_sqlite3() -> bool {
    Command::new("sqlite3")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// SSR CLIENT-LEG (design §4.4/§4.5, blocker #3). An `init` that reads through a
/// **`db` CAF** — the sky-lang.org shape. The `db` binding reaches `Db.open`, so
/// the split routes it to the BACKEND ONLY; kept verbatim, the client `init`'s
/// `Cmd.perform (Db.query db …)` would leave `Undefined name: db` in the wasm
/// frontend. The client-leg fix STRIPS `init`'s command to `Cmd.none` in the
/// frontend (the server settles the read + embeds `#sky-model`; the client boots
/// from that blob), so the client tree compiles WITHOUT the `db` CAF while the
/// backend still SSRs + embeds the resolved rows.
#[test]
#[cfg(unix)]
fn spa_ssr_db_client_leg_excludes_the_db_caf() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_db_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the SSR db-init fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // ── The crux: the FRONTEND (wasm client) source compiles WITHOUT the `db`
    // CAF. `init`'s command is stripped to `Cmd.none`; no `db`/`Db.*` reference
    // survives into the client tree. This assertion holds without a Go toolchain
    // (the frontend `.sky` is generated before any `go build`). ──
    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated frontend entry must exist:\n{log}"));
    // Scan CODE only — the generated frontend carries the module doc comment,
    // which legitimately mentions `db` / `Db.query`. Strip `--` line comments so
    // the assertions test references in code, not prose.
    let frontend_code = strip_line_comments(&frontend);
    assert!(
        !references_word_test(&frontend_code, "db"),
        "SSR client-leg: the frontend tree must NOT reference the `db` CAF:\n{frontend}"
    );
    for needle in ["Db.query", "Db.open", "Std.Db"] {
        assert!(
            !frontend_code.contains(needle),
            "SSR client-leg: the frontend tree must NOT reference `{needle}`:\n{frontend}"
        );
    }
    // The strip landed: init returns `Cmd.none`, and the pure model is preserved.
    assert!(
        frontend_code.contains("init () =") && frontend_code.contains("SpaCmd_.none"),
        "SSR client-leg: the frontend `init` must be stripped to `Cmd.none`:\n{frontend}"
    );
    // The model DECODER (blocker #1/#2) is emitted + wired onto the config, so the
    // client can boot from `#sky-model` — symmetric with the backend embed.
    assert!(
        frontend_code.contains("spaModelDecoder_ jsonStr_ =")
            && frontend_code.contains("SpaCodec_.fromJson (SpaCodec_.auto")
            && frontend_code.contains("|> SpaLib_.withModelDecoder spaModelDecoder_")
            && frontend_code.contains("import Std.Codec"),
        "SSR client-leg: the frontend must emit + wire a model decoder:\n{frontend}"
    );
    // P2 client persistence: the SYMMETRIC model ENCODER is emitted beside the
    // decoder (same `Codec.auto spaModelBlank_`) and wired through the private
    // prepared-codec setter. Lowering proves each capability separately; arbitrary
    // callables still retain the full reference encoder. The protected fields
    // keep the session from the SSR seed on restore.
    assert!(
        frontend_code.contains("spaModelEncoder_ m_ =")
            && frontend_code.contains("SpaCodec_.toJson (SpaCodec_.auto spaModelBlank_) m_")
            && frontend_code.contains("|> spaWithPreparedModelEncoder_ spaPrepareModelEncoder_ spaFinishModelEncoder_ spaModelEncoder_")
            && frontend_code.contains("kernel \"Spa_withPreparedModelEncoder\"")
            && frontend_code.contains("spaPrepareModelEncoder_ unit_ =")
            && frontend_code.contains("spaFinishModelEncoder_ codec_ model_ =")
            && frontend_code.contains("SpaCodec_.toJson codec_ model_")
            && frontend_code.contains("|> SpaLib_.withPersistProtectedFields "),
        "P2: the frontend must emit + wire a model encoder + protected fields:\n{frontend}"
    );

    // ── The BACKEND still resolves + settles the read + embeds the model. ──
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|_| panic!("generated backend entry must exist:\n{log}"));
    for needle in [
        "spaSsrResolveModel spaRoutes_ spaNotFound_ model0 req.path",
        "spaSsrSettleFull routed cmd0 update",
        // The first-paint encoder is typed with the app's model (so a field
        // `init` leaves unconstrained still has a codec element), and every
        // Error in it is redacted before it reaches the page (2daff8eb8).
        "SpaCodec_.toJson (SpaCodec_.auto m_) (SpaError_.redactAllForClient (m_))",
        "spaSsrModelJson_ resolved",
    ] {
        assert!(
            backend.contains(needle),
            "SSR client-leg: the backend must carry `{needle}`:\n{backend}"
        );
    }
    // The `db` CAF DOES survive into the backend (it is server-owned).
    assert!(
        backend.contains("db =") && backend.contains("Db.open"),
        "SSR client-leg: the `db` CAF must remain in the BACKEND tree:\n{backend}"
    );

    // ── Go-gated e2e: the whole thing builds, and (with sqlite3 to seed the DB)
    // the embedded `#sky-model` carries the SERVER-RESOLVED rows a crawler sees. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "SSR client-leg: --target web:app must build end-to-end:\n{log}"
    );
    // The wasm frontend actually links with no `db`/`Db_*` symbol.
    let fe_go =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/sky-out/main.go"))
            .unwrap_or_default();
    if !fe_go.is_empty() {
        assert!(
            !fe_go.contains("Db_query") && !fe_go.contains("Db_open"),
            "SSR client-leg: the emitted wasm frontend Go must contain no Db_* kernel"
        );
    }

    if !required(Need::Sqlite3, have_sqlite3()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let db_path = backend_dir.join("app.db");
    let seed = Command::new("sqlite3")
        .arg(&db_path)
        .arg("CREATE TABLE items(name TEXT); INSERT INTO items(name) VALUES('Alpha Widget'),('Beta Gadget'),('Gamma Gizmo');")
        .status()
        .expect("seed sqlite db");
    assert!(seed.success(), "seeding the sqlite db must succeed");

    let port = 8977u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .env("SSR_DB_PATH", "app.db")
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled SSR db backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("SSR db backend never reported listening on :{port}");
    }
    let items_body = curl_body_p(port, "/items");
    child.kill();

    let items_body = items_body.expect("GET /items should return a body");
    let blob_start = items_body
        .find(r#"<script id="sky-model" type="application/json">"#)
        .expect("the #sky-model blob must be present");
    let blob = &items_body[blob_start..];
    let blob = &blob[..blob.find("</script>").expect("blob must close")];
    assert!(
        blob.contains(r#""page":"ItemsPage""#)
            && blob.contains("Alpha Widget")
            && blob.contains("Gamma Gizmo"),
        "SSR client-leg: the #sky-model blob must decode to the SERVER-RESOLVED \
         rows (from the `db` read the client never runs). Blob was:\n{blob}"
    );
    assert!(
        items_body.contains("data-sky-ssr") && items_body.contains("Item list:"),
        "SSR client-leg: GET /items must carry the server-rendered, crawlable body:\n{items_body}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// HYDRATION-LOSS regression (the sky-lang.org blog bug). A model with a NESTED
/// RECORD collection (`posts : List Post`) must survive the client hydration
/// decoder. The decoder is `Codec.fromJson (Codec.auto blank)`; if `blank` is an
/// INLINE literal (`Codec.auto ({ page = Home, posts = [] })`), the constrained
/// split-frontend module type-checks it to a STRUCTURAL row and lowers the empty
/// `posts = []` with its element type ERASED to `[]any`. `Codec.auto` then
/// reflects `kind interface`, `Codec.fromJson` returns `Err`, and the boot path
/// SILENTLY falls back to `init` — so every `Post` the server embedded in
/// `#sky-model` is dropped on hydration, with no error (the home page, whose
/// model needs no nested record, hydrated fine; the blog list collapsed to empty).
/// The fix hoists the blank to a top-level ANNOTATED binding
/// (`spaModelBlank_ : Model`) so codegen pins the nominal `List Post` element
/// type and the decoder's `Codec.auto` matches the encoder's byte-for-byte.
///
/// `spa-ssr-db` never caught this: its model is `items : List String`, and a
/// `String` element round-trips through `[]any` unharmed.
#[test]
fn spa_ssr_nested_record_model_blank_pins_the_nominal_type_so_hydration_is_lossless() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_nested_record_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the SSR nested-record fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // ── The FIX (no Go toolchain needed): the client model decoder must derive
    // its `Codec.auto` from a top-level ANNOTATED blank binding, NOT an inline
    // literal that erases nested element types to `[]any`. This is the
    // deterministic RED→GREEN gate: pre-fix the frontend had no `spaModelBlank_`
    // binding and used the inline `Codec.auto ({ … })` form. ──
    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .unwrap_or_else(|_| panic!("generated frontend entry must exist:\n{log}"));
    let frontend_code = strip_line_comments(&frontend);
    assert!(
        frontend_code.contains("spaModelBlank_ :") && frontend_code.contains("spaModelBlank_ ="),
        "SSR hydration: the client model blank must be a top-level ANNOTATED \
         binding (`spaModelBlank_ : Model`) so its nested collection element types \
         survive lowering:\n{frontend}"
    );
    assert!(
        frontend_code.contains("SpaCodec_.fromJson (SpaCodec_.auto spaModelBlank_)"),
        "SSR hydration: the decoder must derive `Codec.auto` from the annotated \
         `spaModelBlank_` binding:\n{frontend}"
    );
    assert!(
        !frontend_code.contains("SpaCodec_.fromJson (SpaCodec_.auto ({"),
        "SSR hydration: the decoder must NOT use the inline blank literal that \
         erases nested element types to `[]any`:\n{frontend}"
    );

    // ── Go-gated: the annotated blank type-checks in the constrained frontend
    // module (the risk the fix takes on) and the frontend links, and the emitted
    // Go pins the model's `posts` field to the nominal `Post` record — NOT `[]any`.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "SSR nested-record: --target web:app must build end-to-end (the annotated \
         blank must type-check in the constrained frontend module):\n{log}"
    );
    let fe_go =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/sky-out/main.go"))
            .unwrap_or_default();
    if !fe_go.is_empty() {
        assert!(
            fe_go.contains("Posts []Main_Post_R"),
            "SSR nested-record: the emitted frontend model must pin `posts` to the \
             nominal `Post` record slice (`[]Main_Post_R`); an erased `[]any` field \
             is what `codec_auto` cannot decode → silent hydration loss"
        );
    }

    let _ = std::fs::remove_dir_all(&proj);
}

/// Drop `--` line comments (the generated frontend carries the module doc
/// comment, which mentions `db`/`Db.*` in prose). No `--` appears inside a string
/// literal in the generated frontend's decls, so a per-line cut at the first `--`
/// is sufficient to isolate code.
fn strip_line_comments(src: &str) -> String {
    src.lines()
        .map(|l| match l.find("--") {
            Some(i) => &l[..i],
            None => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whole-word membership test mirroring `spa_split::references_word` (that helper
/// is crate-private). Used only to assert the frontend does not reference `db`.
fn references_word_test(hay: &str, needle: &str) -> bool {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = hay.as_bytes();
    let mut from = 0;
    while let Some(rel) = hay[from..].find(needle) {
        let i = from + rel;
        let before_ok = i == 0 || !is_ident(bytes[i - 1]);
        let after = i + needle.len();
        let after_ok = after >= bytes.len() || !is_ident(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        from = i + needle.len();
    }
    false
}

// Full response BODY of `GET http://127.0.0.1:<port><path>` (P3 e2e helper).
fn curl_body_p(port: u16, path: &str) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = Command::new("curl").args(["-s", &url]).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

// POST a JSON `body` to `path` and return (status_code, response_body). Used by
// the server-side guard test (fix 5): a denied `/_rpc/<Msg>` must answer 403.
fn curl_post_status_body(port: u16, path: &str, body: &str) -> Option<(u32, String)> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = Command::new("curl")
        .args([
            "-s",
            "-w",
            "\n%{http_code}",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            body,
            &url,
        ])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let idx = s.rfind('\n')?;
    let (resp_body, code) = s.split_at(idx);
    let code = code.trim().parse::<u32>().ok()?;
    Some((code, resp_body.to_string()))
}

// POST a JSON `body`, optionally sending a `Cookie:` header, and return
// (status, response body, the `sky_sid=<value>` from a Set-Cookie response
// header if present). Used by the stateless-signed-session e2e: it must capture
// the login cookie and replay it on the admin call. `-D -` dumps the response
// headers to stdout ahead of the body, separated by the first blank line.
fn curl_post_full(
    port: u16,
    path: &str,
    body: &str,
    cookie: Option<&str>,
) -> Option<(u32, String, Option<String>)> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut args: Vec<String> = vec![
        "-s".into(),
        "-D".into(),
        "-".into(),
        "-o".into(),
        "-".into(),
        "-X".into(),
        "POST".into(),
        "-H".into(),
        "Content-Type: application/json".into(),
        "-d".into(),
        body.into(),
    ];
    if let Some(c) = cookie {
        args.push("-H".into());
        args.push(format!("Cookie: {c}"));
    }
    args.push(url);
    let out = Command::new("curl").args(&args).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let mut status = 0u32;
    let mut set_cookie: Option<String> = None;
    let mut body_started = false;
    let mut resp_body = String::new();
    for line in s.lines() {
        if body_started {
            resp_body.push_str(line);
            resp_body.push('\n');
            continue;
        }
        if line.starts_with("HTTP/") {
            if let Some(code) = line.split_whitespace().nth(1) {
                if let Ok(c) = code.parse::<u32>() {
                    status = c;
                }
            }
        } else if line.to_ascii_lowercase().starts_with("set-cookie:") {
            let v = line[line.find(':').unwrap() + 1..].trim();
            // v0.27.0: the Sky.Spa session cookie is `sky_spa` (A-2b).
            if v.starts_with("sky_spa=") {
                set_cookie = Some(v.split(';').next().unwrap_or(v).trim().to_string());
            }
        } else if line.trim().is_empty() {
            body_started = true;
        }
    }
    Some((status, resp_body.trim_end().to_string(), set_cookie))
}

fn signed_session_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-signed-session")
}

/// STATELESS SIGNED SESSION (security). Under `--target web:app` a Sky.Live
/// app's `update` becomes `/_rpc/<Msg>` handlers built from the CLIENT-supplied
/// wire model, so a branch that gates on `model.session` for a trust decision
/// would trust a FORGEABLE wire value. The backend must instead sign the identity
/// projection into an httpOnly `sky_sid` cookie on login and VERIFY that cookie
/// on every RPC, taking the session from the cookie — never from the wire.
///
/// Two layers of proof:
///   * emission (no Go): the backend imports Std.Auth; the admin branch's run
///     model takes `session` from `verifiedSession_` (the cookie), not the wire
///     `p.session`; the login branch signs a Set-Cookie; the session codec is
///     reused from the resolver (Shared), never hand-rolled.
///   * Go-gated e2e: a forged `session={role:admin}` with NO cookie must NOT run
///     the admin effect; a login issues a signed cookie; the admin RPC WITH that
///     cookie runs the effect.
#[test]
#[cfg(unix)]
fn spa_stateless_signed_session_defeats_wire_forgery() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&signed_session_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-signed-session fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let backend = std::fs::read_to_string(proj.join(".split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");

    // (a) the backend signs and verifies through the Spa session kernels, which
    // reuse Std.Auth's HS256 token logic and add the sign-out check.
    assert!(
        backend.contains("SpaFfi_.kernel \"Spa_verifySession\"")
            && backend.contains("SpaFfi_.kernel \"Spa_signSession\""),
        "signed session must use the Spa session kernels:\n{backend}"
    );
    // (b) the admin branch runs against the COOKIE-verified model, never the wire
    // payload. `mAuth` overrides `session` from `verifiedSession_ req base.session`
    // (the init value seeds the no-cookie case), and `update` runs on `mAuth`.
    assert!(
        backend.contains("{ m | session = verifiedSession_ req base.session }"),
        "the guard model must override session from the verified cookie:\n{backend}"
    );
    assert!(
        find_backend_update(&backend, "SaveAdmin", "SaveAdmin p.content", "mAuth").is_some(),
        "the admin branch must run against the cookie-verified model mAuth, not the wire model:\n{backend}"
    );
    assert!(
        backend.contains("verifiedSession_ req initVal ="),
        "the per-field verify helper must be emitted:\n{backend}"
    );
    // the verify helper reads the field codec from the signed claim, and falls
    // back to the init value (never the wire value) when there is no valid cookie.
    assert!(
        backend.contains("case SpaCodec_.fromJson spaSessionCodecSession_ claims.p0 of")
            && backend.contains("if tok == \"\" then\n        initVal"),
        "the verify helper must decode the signed claim and fall back to initVal:\n{backend}"
    );
    // (c) the login branch signs a Set-Cookie around its response.
    assert!(
        backend.contains("signedResponse_ req m2 (SpaServer_.json"),
        "the establishing (login) branch must sign a Set-Cookie:\n{backend}"
    );
    assert!(
        backend.contains(r#"SpaServer_.withCookie "sky_spa" tok (spaSessionCookieAttrs_ ())"#)
            && backend.contains(r#"SpaFfi_.kernel "Spa_sessionCookieAttrs""#),
        "signedResponse_ must set sky_spa with the runtime's attributes (httpOnly + Max-Age):\n{backend}"
    );
    // A-2b / E-3 / A-6 (generator half; the runtime is S2's): the token is read
    // through the runtime (legacy `sky_sid` converted once), every answer moves
    // the cookie to `sky_spa`, and the sign-out store is opened at boot.
    assert!(
        backend.contains("spaSessionToken_ sessionSecret_ req")
            && backend.contains("spaWithSession_ req (")
            && !backend.contains("SpaServer_.getCookie \"sky_sid\""),
        "the session token and cookie move go through the runtime:\n{backend}"
    );
    let main_at = backend.find("\nmain =").expect("a main");
    assert!(
        backend[main_at..].contains("spaSessionBoot_ True"),
        "main opens the sign-out store before it listens:\n{backend}"
    );
    // a SaveAdmin (write-set {note}, no session) must NOT sign a cookie.
    assert!(
        backend.contains("SpaTask_.succeed (SpaServer_.json (SpaCodec_.toJson saveAdminRespCodec"),
        "a branch that does not establish the session must answer plain (no Set-Cookie):\n{backend}"
    );
    // the framework sign-out endpoint exists.
    assert!(
        backend.contains(r#"SpaServer_.rpc "POST /_rpc/__spaSignOut" spaSignOutHandler"#),
        "the sign-out endpoint must be registered:\n{backend}"
    );
    // the session codec is DERIVED (reused from the wire resolver), not hand-rolled.
    let shared = std::fs::read_to_string(proj.join(".split/shared/Shared.sky"))
        .expect("generated shared module must exist");
    assert!(
        shared.contains("spaSessionCodecSession_ : SpaCodec_.Codec (Maybe Session)"),
        "the session field codec must be derived + exported from Shared:\n{shared}"
    );

    // ── Go-gated e2e ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "signed session: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");

    let port = 8979u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            // Pin the signing secret so a lone process signs + verifies with one key.
            .env(
                "SKY_SPA_SESSION_SECRET",
                "0123456789abcdef0123456789abcdef0123456789",
            )
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-signed-session backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-signed-session backend never reported listening on :{port}");
    }

    // (a) forged session, NO cookie → the admin effect must NOT run.
    // `note` rides the request because `SaveAdmin` PRESERVES it on the
    // non-admin / no-session paths (`( model, … )`): without it the server would
    // rebuild `note` as the empty-Model default and clobber the client's value
    // (soundness bug #1). The forged `session` is still overridden server-side.
    // It is a well-formed `Session` (`Codec.auto` keys are snake_case): since
    // v0.29 `Codec.maybe` reads only `null` as `Nothing`, so a malformed one is
    // a 400 before the handler, and only a valid forgery tests the override.
    // The requests come from a page (§30): its token, its tags and the text
    // typed in its field. Only the wire `session` is forged.
    let wire = split_dir_wire(&proj.join(".split"));
    let (mut anon, _) = SpaTab::open(port, "/", &wire);
    let a = anon.rpc(
        "SaveAdmin",
        r#"{"session":{"user_id":"x","role":"admin"},"content":"pwned","note":""}"#,
        &[],
    );
    let forged = Some((a.status, a.head(), a.body));
    let admin_after_forge =
        std::fs::read_to_string(backend_dir.join("admin.txt")).unwrap_or_default();
    // (b) login → a signed sky_sid Set-Cookie; the page loads again signed in.
    let (mut tab, _) = SpaTab::open(port, "/", &wire);
    tab.rpc("LogIn", "{}", &[]);
    let cookie = Some(tab.cookie.clone()).filter(|c| c.starts_with("sky_spa="));
    tab.reload("/");
    // (c) admin WITH the cookie → the admin effect runs.
    let admin_ok = cookie.as_ref().map(|_| {
        let a = tab.rpc(
            "SaveAdmin",
            r#"{"session":null,"content":"legit","note":""}"#,
            &[],
        );
        (a.status, a.head(), a.body)
    });
    let admin_after_ok = std::fs::read_to_string(backend_dir.join("admin.txt")).unwrap_or_default();

    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    let (fcode, _, _) = forged.expect("forged SaveAdmin should return");
    assert_eq!(
        fcode, 200,
        "the handler answers 200 (the inline gate no-ops on a missing session), never a crash"
    );
    assert_eq!(
        admin_after_forge, "",
        "SECURITY: a forged wire session must NOT run the admin effect — admin.txt must be absent/empty, was {admin_after_forge:?}"
    );
    assert!(cookie.is_some(), "login must issue a signed sky_sid cookie");
    let (acode, _, _) = admin_ok.expect("cookie'd SaveAdmin should return");
    assert_eq!(acode, 200, "cookie'd SaveAdmin should answer 200");
    assert_eq!(
        admin_after_ok, "legit",
        "with a valid signed cookie the admin effect MUST run — admin.txt must be \"legit\", was {admin_after_ok:?}"
    );
}

/// v0.27.1 regression (found in a real app). The app declares
/// `type alias Note = { body : String }`. In v0.27.0 each generated
/// `<handler>Inner_` was unannotated and read its request only through
/// `req.body` before the session check, so the lowering typed `req` as `Note`
/// (the one alias with exactly that field set). The generated Go converted the
/// `Request` to `Note` and back, the cookie was lost, and every RPC after
/// sign-in ran signed out. The handler parameter must be `Request`, and an RPC
/// that carries the signed cookie must see the session.
#[test]
#[cfg(unix)]
fn spa_rpc_keeps_its_cookie_when_an_alias_is_exactly_body() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-body-alias"),
        &proj,
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-body-alias fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let backend = std::fs::read_to_string(proj.join(".split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    assert!(
        backend.contains("saveAdminHandlerInner_ : SpaServer_.Handler\n")
            && backend.contains("logInHandlerInner_ : SpaServer_.Handler\n")
            && backend.contains("spaSignOutInner_ : SpaServer_.Handler\n"),
        "every generated inner handler must be annotated `Handler`:\n{backend}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(output.status.success(), "the split must build:\n{log}");
    let backend_dir = proj.join(".split/backend");
    let main_go = std::fs::read_to_string(backend_dir.join("sky-out/main.go"))
        .expect("generated backend Go must exist");
    assert!(
        !main_go.contains("Main_Note_R](v_0)") && !main_go.contains("Inner_(v_0 Main_Note_R)"),
        "the request must never cross the Go boundary as the user's `Note`"
    );

    let port = 8989u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .env(
                "SKY_SPA_SESSION_SECRET",
                "0123456789abcdef0123456789abcdef0123456789",
            )
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-body-alias backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-body-alias backend never reported listening on :{port}");
    }
    // The page's Log in, then (the page loads again with the signed session,
    // as the client does after a sign-in) its Save.
    let (mut tab, _) = SpaTab::open(port, "/", &split_dir_wire(&proj.join(".split")));
    tab.rpc("LogIn", "{}", &[]);
    let cookie = Some(tab.cookie.clone()).filter(|c| c.starts_with("sky_spa="));
    tab.reload("/");
    let admin = cookie.as_ref().map(|_| {
        let a = tab.rpc(
            "SaveAdmin",
            r#"{"session":null,"content":"signed-in","note":""}"#,
            &[],
        );
        (a.status, a.head(), a.body)
    });
    let admin_txt = std::fs::read_to_string(backend_dir.join("admin.txt")).unwrap_or_default();
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    assert!(
        cookie.is_some(),
        "login must issue the signed sky_spa cookie"
    );
    let (code, _, _) = admin.expect("the signed-in SaveAdmin should answer");
    assert_eq!(code, 200, "the signed-in SaveAdmin should answer 200");
    assert_eq!(
        admin_txt, "signed-in",
        "an RPC after sign-in must see the session from its cookie (v0.27.0 lost the \
         cookie through `Note` and ran the RPC signed out); admin.txt was {admin_txt:?}"
    );
}

// Send one request with an optional `Cookie:` header and return (status, every
// `Set-Cookie` line of the answer, in order). `-D -` dumps the response headers
// ahead of the body; the body is discarded.
fn curl_set_cookies(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
    cookie: &str,
) -> (u32, Vec<String>) {
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut args: Vec<String> = vec![
        "-s".into(),
        "-D".into(),
        "-".into(),
        "-o".into(),
        "/dev/null".into(),
        "-X".into(),
        method.into(),
        "-H".into(),
        format!("Cookie: {cookie}"),
    ];
    if let Some(b) = body {
        args.push("-H".into());
        args.push("Content-Type: application/json".into());
        args.push("-d".into());
        args.push(b.into());
    }
    args.push(url);
    let out = Command::new("curl").args(&args).output().expect("run curl");
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let mut status = 0u32;
    let mut cookies = Vec::new();
    for line in s.lines() {
        if line.starts_with("HTTP/") {
            status = line
                .split_whitespace()
                .nth(1)
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
        } else if line.to_ascii_lowercase().starts_with("set-cookie:") {
            cookies.push(line[line.find(':').unwrap() + 1..].trim().to_string());
        }
    }
    (status, cookies)
}

/// v0.29.0: the `sky_spa` session cookie carries a `Max-Age`. Without one it
/// was a browser-session cookie: a browser that clears session cookies on quit
/// dropped a sign-in whose token had weeks to run. `App.withSessionLifetime`
/// sets the lifetime in code (carried into the backend's boot task), the
/// sign-in cookie's Max-Age is that lifetime, and the sign-out write still
/// carries `Max-Age=0`. The same build carries `App.withPersistExclude` to the
/// client config.
#[test]
#[cfg(unix)]
fn spa_session_cookie_has_the_session_lifetime() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-identity-slot");
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&fixture, &proj);
    let main = proj.join("src/Main.sky");
    let src = std::fs::read_to_string(&main).unwrap();
    let src = src.replace(
        "        |> App.withNotFound \"home\"\n",
        "        |> App.withNotFound \"home\"\n        |> App.withSessionLifetime 3600\n        |> App.withPersistExclude [ \"note\" ]\n",
    );
    assert!(
        src.contains("withSessionLifetime 3600"),
        "the fixture changed shape"
    );
    std::fs::write(&main, src).unwrap();
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "the fixture must build:\n{log}");
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let backend = std::fs::read_to_string(backend_dir.join("src/Main.sky")).unwrap();
    assert!(
        backend.contains("applySessionLifetime (3600)"),
        "the lifetime must reach the backend's boot task:\n{backend}"
    );
    // App.withPersistExclude reaches the client config (the wasm frontend
    // built, so the builder type-checks and links there).
    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky")).unwrap();
    assert!(
        frontend.contains("|> Spa.withPersistExcludeFields spaPersistExclude_"),
        "withPersistExclude must reach the client config:\n{frontend}"
    );
    let port = 19653u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&proj)
            .env("PORT", port.to_string())
            .env(
                "SKY_SPA_SESSION_SECRET",
                "0123456789abcdef0123456789abcdef0123456789",
            )
            .env_remove("SKY_SPA_SESSION_LIFETIME")
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let server_log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("backend never reported listening on :{port}:\n{server_log}");
    }
    let sign_in = r#"{"session":null,"kind":"practitioner","uid":"u1"}"#;
    let (_, login) = curl_set_cookies(port, "POST", "/_rpc/SignIn", Some(sign_in), "");
    let spa = login
        .iter()
        .find(|c| c.starts_with("sky_spa=") && !c.starts_with("sky_spa=;"))
        .cloned();
    let token = spa
        .as_deref()
        .and_then(|c| c.split(';').next())
        .map(str::to_string);
    let (_, out) = token
        .as_deref()
        .map(|t| curl_set_cookies(port, "POST", "/_rpc/__spaSignOut", Some("{}"), t))
        .unwrap_or_default();
    child.kill();
    let server_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    let spa = spa.unwrap_or_else(|| panic!("sign-in set no sky_spa: {login:?}\n{server_log}"));
    assert!(
        spa.contains("Max-Age=3600") && spa.contains("HttpOnly"),
        "the sign-in sky_spa cookie must carry the lifetime: {spa}"
    );
    let cleared = out
        .iter()
        .find(|c| c.starts_with("sky_spa="))
        .cloned()
        .unwrap_or_default();
    assert!(
        cleared.contains("Max-Age=0"),
        "the sign-out write must still expire sky_spa: {out:?}"
    );
}

/// RC R-2 (v0.27.0 real-app run). A request that carries the Spa session only
/// under the pre-v0.27 cookie name `sky_sid` is answered with TWO cookies: the
/// session moved to `sky_spa=…` and `sky_sid=; Max-Age=0` to expire the old
/// one (`Spa_sessionCookies`, runtime-go/rt/spa_session_legacy.go). The answer
/// passes through `spaWithSession_` in Sky code, where the response is narrowed
/// into the typed `Response` record (status / body / headers / contentType);
/// only the first cookie crossed that narrowing, so the server-rendered page
/// and every RPC answer sent `sky_spa=…` alone and the browser kept the stale
/// `sky_sid` forever. Both lines must reach the wire, on the SSR page and on
/// an RPC answer.
#[test]
#[cfg(unix)]
fn spa_legacy_cookie_conversion_sends_every_cookie() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    // A routed Std.App app with a session field: its server-rendered page and
    // its RPC answers both pass through `spaWithSession_`.
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-identity-slot");
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&fixture, &proj);
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-identity-slot fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "the fixture must build:\n{log}");
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let backend = std::fs::read_to_string(backend_dir.join("src/Main.sky")).unwrap();
    assert!(
        backend.contains("ssrHandler req =\n    spaWithSession_ req (ssrInner_ req)"),
        "the SSR page must pass through spaWithSession_:\n{backend}"
    );

    let port = 19651u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&proj)
            .env("PORT", port.to_string())
            .env(
                "SKY_SPA_SESSION_SECRET",
                "0123456789abcdef0123456789abcdef0123456789",
            )
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-identity-slot backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let server_log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-identity-slot backend never reported listening on :{port}:\n{server_log}");
    }

    // A signed session token, then sent under the OLD cookie name only.
    let sign_in = r#"{"session":null,"kind":"practitioner","uid":"u1"}"#;
    let login = curl_post_full(port, "/_rpc/SignIn", sign_in, None);
    let token = login
        .as_ref()
        .and_then(|(_, _, c)| c.clone())
        .and_then(|c| c.strip_prefix("sky_spa=").map(str::to_string));
    let legacy = token.as_ref().map(|t| format!("sky_sid={t}"));
    let page = legacy
        .as_deref()
        .map(|c| curl_set_cookies(port, "GET", "/", None, c));
    let rpc = legacy
        .as_deref()
        .map(|c| curl_set_cookies(port, "POST", "/_rpc/SignIn", Some(sign_in), c));
    child.kill();
    let server_log = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);

    let token = token.unwrap_or_else(|| {
        panic!("SignIn must issue a signed sky_spa cookie: {login:?}\n{server_log}")
    });
    // The page converts the session: it moves the token itself to `sky_spa`.
    // The RPC answer signs a fresh `sky_spa` of its own; either way the old
    // `sky_sid` must be expired on the same answer.
    for (what, answer, same_token) in [("the SSR page", page, true), ("an RPC answer", rpc, false)]
    {
        let (code, cookies) = answer.expect("the request must be sent");
        assert_eq!(code, 200, "{what}: status {code}, cookies {cookies:?}");
        let spa_prefix = if same_token {
            format!("sky_spa={token};")
        } else {
            "sky_spa=".to_string()
        };
        assert!(
            cookies.iter().any(|c| c.starts_with(&spa_prefix)),
            "{what} must carry the session on sky_spa: {cookies:?}"
        );
        assert!(
            cookies
                .iter()
                .any(|c| c.starts_with("sky_sid=;") && c.contains("Max-Age=0")),
            "{what} must expire the legacy sky_sid (every cookie reaches the wire): {cookies:?}"
        );
    }
}

fn session_revocation_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-session-revocation")
}

/// Spawn the compiled split backend in `backend_dir` on `port` with `envs`,
/// logging to `<backend_dir>/<log_name>`, and wait for its listening line.
/// Panics (after killing the child) when it never starts.
#[cfg(unix)]
fn spawn_spa_backend(
    backend_dir: &std::path::Path,
    port: u16,
    log_name: &str,
    envs: &[(&str, String)],
) -> ChildGroup {
    let log_path = backend_dir.join(log_name);
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut cmd = Command::new(backend_dir.join("sky-out/app"));
    cmd.current_dir(backend_dir)
        .env("PORT", port.to_string())
        .env(
            "SKY_SPA_SESSION_SECRET",
            "0123456789abcdef0123456789abcdef0123456789",
        )
        .env_remove("SKY_LIVE_STORE")
        .env_remove("SKY_LIVE_STORE_PATH")
        .stdout(log_file.try_clone().unwrap())
        .stderr(log_file);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = ChildGroup::spawn(&mut cmd).expect("spawn the compiled split backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let log = std::fs::read_to_string(&log_path).unwrap_or_default();
        panic!("split backend never reported listening on :{port}:\n{log}");
    }
    child
}

/// SIGN-OUT REVOCATION (security, v0.27.0). The auto-split signs the session
/// projection into the `sky_sid` cookie. Before v0.27.0 that token was checked
/// only by its signature and its 30-day `exp`: sign-out cleared the cookie in
/// the browser, but a copy of the cookie taken before sign-out still signed the
/// user in until it expired. Sky.Live closed the same class in Phase 1A.
///
/// The token now carries a session id (`sid`). Sign-out records the id as ended
/// in the configured session store (for its remaining lifetime), and every
/// verification refuses an ended id. Proven end to end on the built backend:
///
///   * two replicas share one store: a sign-out on replica A refuses the old
///     cookie on A AND on B (the record is in the store, not in a process);
///   * both sign-out paths revoke: the framework endpoint `__spaSignOut` (the
///     client-side sign-out) and a server branch that clears the session;
///   * a fresh sign-in after a sign-out works;
///   * the default store (none configured) keeps the record across a restart,
///     and a cookie that was NOT signed out still works after the restart.
#[test]
#[cfg(unix)]
fn spa_sign_out_revokes_the_signed_session_cookie() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&session_revocation_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-session-revocation fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let backend = std::fs::read_to_string(proj.join(".split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");

    // Emission: verification and signing go through the revocation-aware
    // kernels, and the sign-out endpoint ends the session server-side.
    assert!(
        backend.contains("SpaFfi_.kernel \"Spa_verifySession\"")
            && backend.contains("case spaVerifySession_ sessionSecret_ tok of"),
        "the verify helper must check revocation (Spa_verifySession):\n{backend}"
    );
    assert!(
        !backend.contains("Auth.verifyToken sessionSecret_"),
        "no verify path may skip the revocation check:\n{backend}"
    );
    assert!(
        backend.contains("SpaFfi_.kernel \"Spa_signSession\"")
            && backend.contains("signedResponse_ req m2 (SpaServer_.json"),
        "the establishing branch must sign through Spa_signSession with the request:\n{backend}"
    );
    assert!(
        backend.contains("SpaFfi_.kernel \"Spa_endSession\"")
            && backend.contains("spaEndSession_ sessionSecret_"),
        "the sign-out endpoint must end the session server-side:\n{backend}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "revocation fixture: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".split/backend");
    let wire = split_dir_wire(&proj.join(".split"));
    let admin = || std::fs::read_to_string(backend_dir.join("admin.txt")).unwrap_or_default();
    // Each request comes from a page loaded with the cookie under test, as a
    // browser holding that cookie sends it (§30: the page token and tags).
    // The page saves the text in its draft field, so any text is one it sends.
    let page = |port: u16, cookie: &str| {
        let mut tab = SpaTab::blank(port, &wire);
        tab.cookie = cookie.to_string();
        tab.reload("/");
        tab
    };
    let sky_spa = |a: &spa_client::Answer| -> Option<String> {
        a.header("set-cookie")?
            .lines()
            .find(|l| l.starts_with("sky_spa="))
            .map(|l| l.split(';').next().unwrap_or("").to_string())
    };
    let call = |port: u16, msg: &str, body: &str, cookie: &str| {
        let a = page(port, cookie).rpc(msg, body, &[]);
        let c = sky_spa(&a);
        (a.status, a.body, c)
    };
    let save = |port: u16, content: &str, cookie: &str| {
        call(
            port,
            "SaveAdmin",
            &format!(r#"{{"session":null,"content":"{content}","note":""}}"#),
            cookie,
        )
    };

    // ── Phase 1: two replicas sharing one sqlite session store. ──
    let shared_db = proj.join("shared-sessions.db");
    let store_env = vec![
        ("SKY_LIVE_STORE", "sqlite".to_string()),
        (
            "SKY_LIVE_STORE_PATH",
            shared_db.to_string_lossy().to_string(),
        ),
    ];
    let (pa, pb) = (8986u16, 8987u16);
    let mut a = spawn_spa_backend(&backend_dir, pa, "replica-a.log", &store_env);
    let mut b = spawn_spa_backend(&backend_dir, pb, "replica-b.log", &store_env);

    let login = call(pa, "LogIn", "{}", "");
    let c1 = login.2.clone().expect("LogIn must issue a sky_sid cookie");
    let r_one = save(pb, "one", &c1);
    let after_one = admin();
    let signout = call(pa, "__spaSignOut", "{}", &c1);
    let r_two = save(pa, "two", &c1);
    let after_two = admin();
    let r_three = save(pb, "three", &c1);
    let after_three = admin();
    let login2 = call(pb, "LogIn", "{}", "");
    let c2 = login2
        .2
        .clone()
        .expect("a second LogIn must issue a cookie");
    let r_four = save(pa, "four", &c2);
    let after_four = admin();
    let logout = call(pa, "LogOut", r#"{"note":""}"#, &c2);
    let r_five = save(pb, "five", &c2);
    let after_five = admin();

    a.kill();
    b.kill();
    let replica_logs = format!(
        "{}\n{}",
        std::fs::read_to_string(backend_dir.join("replica-a.log")).unwrap_or_default(),
        std::fs::read_to_string(backend_dir.join("replica-b.log")).unwrap_or_default()
    );

    // ── Phase 2: the default store (none configured), across a restart. ──
    let _ = std::fs::remove_file(backend_dir.join("admin.txt"));
    let pc = 8988u16;
    let mut c = spawn_spa_backend(&backend_dir, pc, "default-1.log", &[]);
    let c4 = call(pc, "LogIn", "{}", "")
        .2
        .expect("LogIn on the default store must issue a cookie");
    let c5 = call(pc, "LogIn", "{}", "")
        .2
        .expect("a second LogIn on the default store must issue a cookie");
    let signout4 = call(pc, "__spaSignOut", "{}", &c4);
    c.kill();
    let mut c = spawn_spa_backend(&backend_dir, pc, "default-2.log", &[]);
    let r_six = save(pc, "six", &c4);
    let after_six = admin();
    let r_seven = save(pc, "seven", &c5);
    let after_seven = admin();
    c.kill();
    let default_logs = format!(
        "{}\n{}",
        std::fs::read_to_string(backend_dir.join("default-1.log")).unwrap_or_default(),
        std::fs::read_to_string(backend_dir.join("default-2.log")).unwrap_or_default()
    );
    let data_dir_db = backend_dir.join(".skydata/spa-sessions.db");
    let default_store_on_disk = data_dir_db.is_file();
    let _ = std::fs::remove_dir_all(&proj);

    let ctx = format!("replica logs:\n{replica_logs}\ndefault-store logs:\n{default_logs}");
    assert_eq!(r_one.0, 200, "{ctx}");
    assert_eq!(
        after_one, "one",
        "a valid cookie must act as the signed-in admin on the other replica: {ctx}"
    );
    assert_eq!(
        signout.0, 200,
        "the sign-out endpoint must answer 200: {ctx}"
    );
    assert!(
        signout.2.as_deref() == Some("sky_spa="),
        "the sign-out endpoint must clear the cookie, got {:?}: {ctx}",
        signout.2
    );
    assert_eq!(r_two.0, 200, "{ctx}");
    assert_eq!(
        after_two, "one",
        "SECURITY: a cookie copied before sign-out must NOT act as the user after sign-out (same replica): {ctx}"
    );
    assert_eq!(r_three.0, 200, "{ctx}");
    assert_eq!(
        after_three, "one",
        "SECURITY: a sign-out on replica A must refuse the old cookie on replica B: {ctx}"
    );
    assert_eq!(r_four.0, 200, "{ctx}");
    assert_eq!(
        after_four, "four",
        "a fresh sign-in after a sign-out must work: {ctx}"
    );
    assert_eq!(logout.0, 200, "{ctx}");
    assert!(
        logout.2.is_some(),
        "the server sign-out branch re-issues the (signed-out) cookie: {ctx}"
    );
    assert_eq!(r_five.0, 200, "{ctx}");
    assert_eq!(
        after_five, "four",
        "SECURITY: a server-branch sign-out must refuse the pre-sign-out cookie: {ctx}"
    );
    assert_eq!(signout4.0, 200, "{ctx}");
    assert!(
        default_store_on_disk,
        "with no store configured the record must live in the data dir: {ctx}"
    );
    assert_eq!(r_six.0, 200, "{ctx}");
    assert_eq!(
        after_six, "",
        "SECURITY: a signed-out cookie must stay refused after a restart (default store): {ctx}"
    );
    assert_eq!(r_seven.0, 200, "{ctx}");
    assert_eq!(
        after_seven, "seven",
        "a cookie that was NOT signed out must still work after a restart: {ctx}"
    );
}

// HTTP status code + Content-Type of `GET http://127.0.0.1:<port><path>`.
fn curl_status_ctype(port: u16, path: &str) -> Option<(u32, String)> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = Command::new("curl")
        .args([
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code} %{content_type}",
            &url,
        ])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let mut it = s.splitn(2, ' ');
    let code = it.next()?.trim().parse::<u32>().ok()?;
    let ctype = it.next().unwrap_or("").trim().to_string();
    Some((code, ctype))
}

/// BUG-3. A type error must surface as the actual diagnostic (file:line +
/// caret), not a bare `1 type error(s)` count that discards where the error
/// is. Since v0.27.0 the build type-checks the user's own source before it
/// synthesises the client entry, so the error is reported at the user's line
/// (the `view` field of `App.app`), never in the synthesised entry.
/// Type-checking happens before any `go build`, so no Go is needed.
#[test]
fn web_app_type_error_reports_file_line_not_just_a_count() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // `view` returns an `Int`, so the synthesised `Ui.layout [] (view model_)`
    // cannot type-check — a deterministic single type error in the derived entry.
    let main_sky = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Std.App as App
import Std.Sub as Sub
import Std.Cmd as Cmd
import Std.Ui as Ui


type alias Model =
    { count : Int }


type Msg
    = Noop


init : () -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Noop ->
            ( model, Cmd.none )


view : Model -> Int
view model =
    model.count


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = subscriptions
        }
        |> App.withNotFound ()


main : Task Error ()
main =
    App.run app
"#;
    let proj = scratch_std_app("brokenentry", main_sky);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        !output.status.success(),
        "a broken synthesised entry must fail the build"
    );
    // The rendered diagnostic — an Elm-style TYPE ERROR block with a file:line
    // header — must be present (BUG-3: the count alone used to be all we got).
    assert!(
        log.contains("TYPE ERROR") && log.contains("[E2"),
        "BUG-3: the actual type diagnostic (file:line + code) must be shown, not just a count:\n{log}"
    );
    // …at the user's own line, the `view` field, not in a synthesised file.
    assert!(
        log.contains("src/Main.sky:")
            && log.contains("in the `view` field of the record passed to `Std.App.app`")
            && !log.contains("SYNTHESISED"),
        "the error is reported at the user's `view` field:\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

/// Multi-module TEA auto-split (the sky-lang.org SPA-SSR shape). The TEA core is
/// factored into SHARED modules — `Msg`/`Model`/`Page` in `State`, `init` in
/// `Data`, the route table in `Routes` — not the entry. `sky build --target
/// web:app` must resolve each through the module/import graph, not the entry
/// source text:
///
///   * GAP-A: inject the `Applied<Msg>` RPC-response variants into `State`'s
///     (imported) `Msg` union so the wasm FRONTEND compiles — the generated
///     frontend `update` references `AppliedSaveItem`, undefined before the fix
///     (`E1001`). And `Shared` must not re-import the TEA siblings (they reach
///     `Msg`), or the frontend cycles (`E1010`).
///   * GAP-B: resolve `init`'s DECLARING module (`Data`) for the GET-safe scan so
///     the SSR settle runs and `#sky-model` carries REAL resolved data.
///   * GAP-C: SSR the `/items` route whose literal lives in the sibling `Routes`
///     module, not inline in `spaRoutes_` — a non-root route must 200 with
///     server-rendered content, not fall through to `Server.static` (404).
///
/// The security spine still holds: the effectful `Store` module is backend-only
/// and never reaches the wasm frontend.
#[test]
#[cfg(unix)]
fn splits_a_multi_module_app_with_tea_core_in_imported_modules() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&ssr_multimodule_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the multi-module SSR fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // The split ran + the emitted trees type-checked.
    assert!(
        log.contains("client/server split") || log.contains("Built Std.App entry"),
        "the split must run (emitted frontend + backend type-checked):\n{log}"
    );

    // GAP-A: the FRONTEND copy of the imported `Msg` module (`State`) carries the
    // generated `Applied<Msg>` variants + the `Shared` import they need.
    let fe_state =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/State.sky"))
            .expect("generated frontend State.sky must exist");
    assert!(
        fe_state.contains("| AppliedSaveItem (Result Error SaveItemResp)"),
        "GAP-A: the `Applied<Msg>` variant must be injected into the imported `Msg` union:\n{fe_state}"
    );
    assert!(
        fe_state.contains("import Shared"),
        "GAP-A: the injected Msg module must import `Shared` for the `<Msg>Resp` payload types:\n{fe_state}"
    );

    // GAP-A security spine: the effectful `Store` module never reaches the
    // frontend, and no server effect (`writeFile`/`saveItems`) leaks into it.
    assert!(
        !proj
            .join(".skyapp/web-app/.split/frontend/src/Store.sky")
            .exists(),
        "the backend-only `Store` module must NOT be emitted into the wasm frontend"
    );
    let fe_main =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .expect("generated frontend Main.sky must exist");
    // The `SaveItem` server branch is rewritten to an RPC (proving the effect
    // stays server-side); the frontend never calls `Store.saveItems` directly.
    assert!(
        fe_main.contains("SpaLib_.rpc") && fe_main.contains("/_rpc/SaveItem"),
        "GAP-A: the server branch must be rewritten to an RPC in the frontend (effect stays server-side):\n{fe_main}"
    );

    // GAP-A cycle guard: `Shared` must not re-import the TEA sibling modules
    // (they reach `Msg`, which imports `Shared`) — that would be an `E1010`.
    let fe_shared =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Shared.sky"))
            .expect("generated frontend Shared.sky must exist");
    for sib in ["import State", "import Data", "import Routes"] {
        assert!(
            !fe_shared.contains(sib),
            "GAP-A: `Shared` must not import the TEA sibling `{sib}` (cycle):\n{fe_shared}"
        );
    }

    // GAP-B + GAP-C at the backend-source level.
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend Main.sky must exist");
    assert!(
        backend.contains("spaSsrSettleFull routed cmd0 update"),
        "GAP-B: `init` (in the sibling `Data`) must be resolved GET-safe → a data-resolve settle:\n{backend}"
    );
    assert!(
        backend.contains("spaPageRoute_ \"/items\" ssrHandler"),
        "GAP-C: the `/items` route (literal in the sibling `Routes`) must be SSR-registered:\n{backend}"
    );
    let items_at = backend.find("spaPageRoute_ \"/items\" ssrHandler");
    let static_at = backend.find("SpaServer_.staticNotFound \"/\" \"../frontend/dist\" ssrHandler");
    assert!(
        items_at.is_some() && static_at.is_some() && items_at < static_at,
        "GAP-C: per-route SSR routes must precede the static NotFound fallback:\n{backend}"
    );

    // ── Go-gated: the wasm FRONTEND built + the backend serves REAL per-route
    // data. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "--target web:app must build end-to-end:\n{log}"
    );

    // GAP-A: the wasm frontend built to a hashed bundle (no `E1001`).
    let dist = proj.join(".skyapp/web-app/.split/frontend/dist");
    assert!(
        dist_has_wasm(&dist),
        "GAP-A: the wasm frontend must build to a content-hashed main.<hash>.wasm:\n{log}"
    );

    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    // Stage the data the settle reads (init: File.readFile "data/items.json").
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    std::fs::copy(
        proj.join("data/items.json"),
        backend_dir.join("data/items.json"),
    )
    .unwrap();

    let port = 8976u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled multi-module SSR backend");
    let ready = wait_for_spa_backend(&log_path, 80);
    if !ready {
        let _ = child.kill();
        let mut buf = String::new();
        use std::io::Read as _;
        let _ = std::fs::File::open(&log_path).and_then(|mut f| f.read_to_string(&mut buf));
        let _ = std::fs::remove_dir_all(&proj);
        panic!("multi-module SSR backend never reported listening on :{port}\nlog:\n{buf}");
    }
    let items_body = curl_body_p(port, "/items");
    let home_body = curl_body_p(port, "/");
    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    let items_body = items_body.expect("GET /items should return a body");
    let home_body = home_body.expect("GET / should return a body");

    // GAP-C + GAP-B: `/items` server-renders the RESOLVED item list (not a 404 /
    // loading state).
    assert!(
        items_body.contains("data-sky-ssr")
            && items_body.contains("Item list:")
            && items_body.contains("Alpha Widget")
            && items_body.contains("Beta Gadget")
            && items_body.contains("Gamma Gizmo"),
        "GAP-B/C: GET /items must carry the SERVER-RESOLVED item list. Body was:\n{items_body}"
    );
    // GAP-B: the embedded #sky-model blob carries the resolved model.
    let blob_start = items_body
        .find(r#"<script id="sky-model" type="application/json">"#)
        .expect("GAP-B: the #sky-model blob must be present");
    let blob = &items_body[blob_start..];
    let blob = &blob[..blob.find("</script>").expect("blob must close")];
    assert!(
        blob.contains(r#""page":"ItemsPage""#) && blob.contains("Alpha Widget"),
        "GAP-B: the #sky-model blob must decode to the RESOLVED model. Blob was:\n{blob}"
    );
    // Per-route body: `/` renders Home, not the Items view.
    let home_app = {
        let s = home_body
            .find(r#"<div id="app""#)
            .expect("home #app must exist");
        let e = home_body
            .find(r#"<script id="sky-model""#)
            .unwrap_or(home_body.len());
        &home_body[s..e]
    };
    assert!(
        home_app.contains("Welcome home") && !home_app.contains("Item list:"),
        "GAP-C: GET / must render Home's own view, not the Items view:\n{home_app}"
    );
}

// ---------------------------------------------------------------------------
// GAP-1 + GAP-2: `update` in a sibling module, and per-binding subset of a
// MIXED module (pure helper next to server effects). Both are GENERATOR-side.
// ---------------------------------------------------------------------------

fn sibling_update_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-sibling-update/src/Main.sky")
}

fn sibling_update_msg_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/spa-sibling-update-msg/src/Main.sky")
}

fn mixed_purity_fixture_entry() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-mixed-purity/src/Main.sky")
}

/// Strip Sky comments (`--` line, `{- -}` block) from `src` so the leak-grep
/// tests CODE, never a docstring. A fixture's own doc-comment legitimately names
/// the server helper it drops (`persist`, `Db`), and a comment can neither run an
/// effect nor import a module — so a name that survives ONLY in a comment is not
/// a leak. Best-effort (does not special-case string literals), sufficient for
/// the generated split sources, which carry no `--` inside string literals.
fn strip_sky_comments(src: &str) -> String {
    // Block comments first (nestable), then line comments.
    let mut no_block = String::with_capacity(src.len());
    let bytes: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut depth = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        let c2 = bytes.get(i + 1).copied();
        if c == '{' && c2 == Some('-') {
            depth += 1;
            i += 2;
            continue;
        }
        if depth > 0 && c == '-' && c2 == Some('}') {
            depth -= 1;
            i += 2;
            continue;
        }
        if depth == 0 {
            no_block.push(c);
        } else if c == '\n' {
            no_block.push('\n');
        }
        i += 1;
    }
    no_block
        .lines()
        .map(|l| l.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Concatenate every `*.sky` file under `dir` (recursively) into one string —
/// the whole-tree leak-grep surface, COMMENTS STRIPPED. A server kernel /
/// tainted-helper name found ANYWHERE under `frontend/` is a security leak, so
/// the check must see the whole subtree, not just `Main.sky`.
fn concat_sky_tree(dir: &std::path::Path) -> String {
    let mut out = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|s| s.to_str()) == Some("sky") {
                out.push_str(&format!("\n----- {} -----\n", p.display()));
                out.push_str(&strip_sky_comments(
                    &std::fs::read_to_string(&p).unwrap_or_default(),
                ));
            }
        }
    }
    out
}

/// Build the generated backend (native) + frontend (wasm) of a split, Go-gated.
fn build_both_legs(out: &std::path::Path) {
    if !required(Need::Go, have_go()) {
        return;
    }
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(backend_build.success(), "backend must build natively");
    assert!(
        out.join("backend/sky-out/app").is_file(),
        "backend build must produce sky-out/app"
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(frontend_build.success(), "frontend must build to wasm");
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend build must stage a content-hashed main.<hash>.wasm"
    );
}

/// GAP-1: the TEA `update` lives in a SIBLING module (`Update`), its `Msg` in a
/// THIRD module (`Msgs`). The split must regenerate the partitioned `update` IN
/// its own frontend module copy — the pure arm client-local, the server arm an
/// RPC — and NEVER leak the server helper (`persist` -> `Db`) or the backend-only
/// `Conn` connection into the wasm frontend. Was refused before this fix.
#[test]
fn sibling_module_update_regenerates_in_its_own_frontend_copy() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            sibling_update_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split must succeed when `update` lives in a sibling module (GAP-1)"
    );

    // The sibling `update` is regenerated IN its own frontend module copy.
    let front_update = std::fs::read_to_string(out.join("frontend/src/Update.sky"))
        .expect("the frontend Update module must exist");
    assert!(
        front_update.contains("cleanDraft"),
        "the pure client helper `cleanDraft` must reach the frontend Update copy:\n{front_update}"
    );
    assert!(
        front_update.contains("SpaLib_.rpc") && front_update.contains("/_rpc/Save"),
        "the server arm `Save` must become an RPC in the frontend Update copy:\n{front_update}"
    );

    // SECURITY — no server kernel / tainted helper / backend-only module anywhere
    // in the frontend tree.
    let front_tree = concat_sky_tree(&out.join("frontend"));
    for needle in [
        "Db.",
        "persist",
        "loadTodos",
        "saveTodos",
        "import Conn",
        "Conn.",
        "System.getenv",
        "File.",
    ] {
        assert!(
            !front_tree.contains(needle),
            "SECURITY LEAK: frontend tree contains `{needle}`:\n{front_tree}"
        );
    }
    assert!(
        !out.join("frontend/src/Conn.sky").exists(),
        "SECURITY LEAK: the backend-only Conn module must NOT be in the frontend"
    );

    // The backend keeps the effect + exposes the RPC endpoint.
    let back_update = std::fs::read_to_string(out.join("backend/src/Update.sky")).unwrap();
    assert!(
        back_update.contains("persist") && back_update.contains("Db.query"),
        "backend Update must keep the server helper `persist` -> `Db` (it runs it):\n{back_update}"
    );
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("SpaServer_.rpc \"POST /_rpc/Save\""),
        "backend must expose the generated RPC endpoint for `Save`:\n{back}"
    );

    build_both_legs(&out);
    let _ = std::fs::remove_dir_all(&out);
}

/// GAP-1 compose case: `update` AND `Msg` both live in the SIBLING module. The
/// module's frontend copy composes TWO per-module transforms — inject the
/// `Applied<Msg>` RPC variants into the `Msg` union, THEN regenerate `update` —
/// and still leaks no server binding.
#[test]
fn sibling_module_update_and_msg_compose_in_one_frontend_copy() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            sibling_update_msg_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split must succeed when `update` + `Msg` share a sibling module (GAP-1 compose)"
    );

    let front_update = std::fs::read_to_string(out.join("frontend/src/Update.sky"))
        .expect("the frontend Update module must exist");
    // GAP-A: the Applied<Msg> variant is injected into the Msg union here.
    assert!(
        front_update.contains("AppliedSave"),
        "the `AppliedSave` RPC variant must be injected into the sibling `Msg` union:\n{front_update}"
    );
    // GAP-1: update regenerated with the RPC arm + the pure helper.
    assert!(
        front_update.contains("cleanDraft")
            && front_update.contains("SpaLib_.rpc")
            && front_update.contains("/_rpc/Save"),
        "the sibling `update` must be regenerated (pure arm + RPC arm):\n{front_update}"
    );

    let front_tree = concat_sky_tree(&out.join("frontend"));
    for needle in [
        "Db.",
        "persist",
        "import Conn",
        "Conn.",
        "System.getenv",
        "File.",
    ] {
        assert!(
            !front_tree.contains(needle),
            "SECURITY LEAK: frontend tree contains `{needle}`:\n{front_tree}"
        );
    }

    build_both_legs(&out);
    let _ = std::fs::remove_dir_all(&out);
}

/// GAP-2: a MIXED module (`Store`) holds a PURE helper (`formatTotal`, called by
/// a CLIENT `update` arm) ALONGSIDE server effects (File / env / a 3-hop server
/// chain / a higher-order server pass). The split must emit a FRONTEND copy of
/// `Store` containing ONLY `formatTotal` — dropping every server binding — while
/// the backend copy stays the FULL module. Was refused before this fix.
#[test]
fn mixed_module_emits_pure_subset_to_frontend_effects_stay_backend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            mixed_purity_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split must succeed on a mixed-purity module (GAP-2)"
    );

    // The frontend Store subset exists and carries ONLY the pure helper.
    let front_store = std::fs::read_to_string(out.join("frontend/src/Store.sky"))
        .expect("the frontend Store subset must exist");
    assert!(
        front_store.contains("formatTotal"),
        "the pure helper `formatTotal` must reach the frontend Store subset:\n{front_store}"
    );

    // SECURITY — no server binding anywhere in the frontend tree.
    let front_tree = concat_sky_tree(&out.join("frontend"));
    for needle in [
        "File.",
        "System.getenv",
        "loadTodos",
        "saveTodos",
        "deepLoad",
        "midLoad",
        "leafLoad",
        "dataDir",
        "loadEach",
        "Db.",
    ] {
        assert!(
            !front_tree.contains(needle),
            "SECURITY LEAK: frontend tree contains `{needle}`:\n{front_tree}"
        );
    }

    // The frontend `update` keeps the client arm (via `formatTotal`) and RPCs the
    // server arm; the backend keeps the File effect.
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    assert!(
        front.contains("formatTotal") && front.contains("/_rpc/Add"),
        "frontend Main must call `formatTotal` (client) and RPC `Add` (server):\n{front}"
    );
    let back_store = std::fs::read_to_string(out.join("backend/src/Store.sky")).unwrap();
    assert!(
        back_store.contains("File.") && back_store.contains("loadTodos"),
        "backend Store must keep the FULL module (File effects):\n{back_store}"
    );

    build_both_legs(&out);
    let _ = std::fs::remove_dir_all(&out);
}

// ---------------------------------------------------------------------------
// G5: `init`'s returned MODEL embeds a server read the wasm client cannot
// reproduce — the split must REFUSE with actionable guidance, not emit a
// frontend that references the backend-only read or silently drop the data.
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = <repo>/rust/crates/sky
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .canonicalize()
        .expect("repo root")
}

fn init_model_read_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-init-model-read")
}

/// G5 refusal: `init` bakes a server read (`loadAll` -> `Db`) into its returned
/// MODEL. The split must return `Err` naming the read + the deferral fix, and
/// must NOT have written a frontend that references `loadAll` / `Db.` / `db`.
#[test]
fn init_model_embedding_a_server_read_is_refused_with_guidance() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let res = project::spa_split::generate(
        &repo_root(),
        &init_model_read_fixture_dir(),
        Some("Main"),
        &out,
        None,
        None,
    );

    let err = match res {
        Err(e) => e,
        Ok(_) => panic!(
            "a server read baked into `init`'s returned model must REFUSE the split (the wasm client cannot reproduce it)"
        ),
    };
    // Names the offending read and points at the deferral fix.
    assert!(
        err.contains("init") && err.contains("model"),
        "the refusal must be about `init`'s returned model, got:\n{err}"
    );
    assert!(
        err.contains("loadAll") || err.contains("Db"),
        "the refusal must NAME the offending server read (`loadAll` / `Db`), got:\n{err}"
    );
    assert!(
        err.contains("command") && err.contains("Got"),
        "the refusal must give the fix (defer to `init`'s command + a `Got<Field>` arm), got:\n{err}"
    );

    // Because it refused, NO frontend that references the backend-only read may
    // have been written — no silent leak, no dropped data.
    let front_dir = out.join("frontend");
    if front_dir.exists() {
        let front_tree = concat_sky_tree(&front_dir);
        for needle in ["loadAll", "Db.", "db "] {
            assert!(
                !front_tree.contains(needle),
                "REFUSED split must not have written a frontend referencing `{needle}`:\n{front_tree}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&out);
}

/// No false positive: the SUPPORTED deferred pattern — a server read placed in
/// `init`'s COMMAND (`Cmd.perform (Db.query …) GotItems`) with a PURE returned
/// model (`{ page = Home, items = [] }`) — must NOT trip the G5 refusal. Uses the
/// existing `spa-ssr-db` fixture, whose model is pure and read is in the command.
#[test]
fn server_read_deferred_to_init_command_is_not_refused() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let res = project::spa_split::generate(
        &repo_root(),
        &ssr_db_fixture_dir(),
        Some("Main"),
        &out,
        None,
        None,
    );

    // It may succeed, or fail for an UNRELATED reason, but it must NEVER fail
    // with the init-model refusal — the read is deferred to the command.
    if let Err(e) = &res {
        assert!(
            !e.contains("returned model embeds server read"),
            "the deferred-command pattern must NOT trip the init-model refusal (false positive):\n{e}"
        );
    }

    let _ = std::fs::remove_dir_all(&out);
}

/// A server branch's command runs — the end-to-end behaviour gate. `Reload`
/// returns `Cmd.perform (File.readFile "data/note.txt") Reloaded`, and
/// `Reloaded (Ok raw)` writes `raw` into `note`. Before server chaining the
/// generated handler DISCARDED the command, so `POST /_rpc/Reload` answered
/// with nothing. `Reloaded` is a client arm, so the RPC runs the read and
/// answers with its result, which the client dispatches as `Reloaded` (it runs
/// in the client, on the model the client holds when the read ends). Builds +
/// RUNS the backend, then POSTs — Go-gated (needs the toolchain + curl).
#[test]
#[cfg(unix)]
fn server_internal_chain_e2e_post_reload_returns_file_note() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    // 1. Generate the split.
    let status = Command::new(SKY)
        .args([
            "spa-split",
            server_chain_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    // 2. Build the backend natively.
    let backend_dir = out.join("backend");
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&backend_dir)
        .output()
        .expect("run sky build (backend)");
    assert!(
        backend_build.status.success(),
        "backend must build:\n{}",
        String::from_utf8_lossy(&backend_build.stderr)
    );

    // 3. The file the chain reads. `File.readFile "data/note.txt"` resolves
    // relative to the process CWD, so plant it under the backend dir.
    let note_body = "hello-from-the-server-chain";
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    std::fs::write(backend_dir.join("data/note.txt"), note_body).unwrap();

    // 4. Run the backend, wait for it to listen.
    let port = 8953u16;
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend build must produce sky-out/app");
    let log_path = backend_dir.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .env("ENV", "production")
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(log.try_clone().unwrap())
            .stderr(log),
    )
    .expect("spawn the compiled backend");

    let ready = wait_for_listening_substr(&log_path, port, 120);
    if !ready {
        let _ = child.kill();
        let mut buf = String::new();
        use std::io::Read as _;
        let _ = std::fs::File::open(&log_path).and_then(|mut f| f.read_to_string(&mut buf));
        let _ = std::fs::remove_dir_all(&out);
        panic!("backend never reported listening on :{port}\nlog:\n{buf}");
    }

    // 5. POST /_rpc/Reload (the page's Reload button) with an empty read-set
    // body; the response must carry the file's contents in `note`.
    let (mut tab, _) = SpaTab::open(port, "/", &split_dir_wire(&out));
    let body = tab.rpc("Reload", "{}", &[]).body;

    child.kill();
    let _ = std::fs::remove_dir_all(&out);

    assert!(
        body.contains(note_body),
        "POST /_rpc/Reload must run the File read server-side and return its result \
         (`{note_body}`), but the response was:\n{body}"
    );
}

// Wait until the server's log carries a line containing "listening" and `:port`.
fn wait_for_listening_substr(log_path: &std::path::Path, port: u16, tries: u32) -> bool {
    use std::io::Read as _;
    let needle = format!(":{port}");
    for _ in 0..tries {
        if let Ok(mut f) = std::fs::File::open(log_path) {
            let mut buf = String::new();
            if f.read_to_string(&mut buf).is_ok() {
                if buf
                    .lines()
                    .any(|l| l.to_lowercase().contains("listening") && l.contains(&needle))
                {
                    return true;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    false
}

// POST `data` as JSON to `http://127.0.0.1:<port><path>`, returning the body.
fn curl_post(port: u16, path: &str, data: &str) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let out = Command::new("curl")
        .args([
            "-s",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            data,
            &url,
        ])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Higher-order guard-wrapper narrowing + the whole-model+Msg-arg request-record
/// fix, end-to-end through the real `sky spa-split` generator.
///
/// `Edit id -> requireSession model (\_ -> ( { model | picked = …, label = … },
/// Cmd.none ))` is a guard-wrapped server branch. Before the fix the bare `model`
/// passed to `requireSession` made the whole arm reads_whole / writes_whole: the
/// RPC `Req` carried the WHOLE model and the frontend sent bare `model`, which has
/// no `id` field the backend `Req` expects (`record is missing field(s): id`).
/// After the fix the arm narrows to the continuation's write-set {label, picked}
/// and the guard's read-set {session}, and the frontend sends `{ session = …, id =
/// id }` — the Msg arg included, `secret` / `basket` excluded.
///
/// `SaveAll tagStr` is a GENUINELY whole-model server branch (opaque thread
/// through `Result.withDefault`) that ALSO binds a Msg arg. Its frontend request
/// MUST be an explicit record of every model field PLUS `tagStr`, NEVER bare
/// `model` — the residual-soundness guard for the whole-model+Msg-arg send.
#[test]
fn guard_wrapper_narrows_and_whole_model_msg_arg_send_is_explicit() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            guard_wrapper_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on the guard-wrapper app"
    );

    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();

    // SECURITY: the guard's effect never leaks into the client.
    for needle in ["File.", "saveN"] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`:\n{front}"
        );
    }

    // Edit — the guard-wrapper arm. The frontend request narrows to the guard's
    // read {session} PLUS the Msg arg `id`; it is NOT bare `model` and it CARRIES
    // `id` (the missing-field bug the fix closes).
    assert!(
        front.contains("\"/_rpc/Edit\""),
        "frontend must call the RPC boundary for the Edit server branch:\n{front}"
    );
    assert!(
        front.contains("id = id"),
        "Edit's frontend request MUST carry the Msg arg `id` (was dropped by the bare-model send):\n{front}"
    );
    assert!(
        !front.contains("\"/_rpc/Edit\" model "),
        "Edit's frontend request MUST NOT be bare `model` (misses `id`, and carries untouched fields):\n{front}"
    );
    assert!(
        front.contains("session = model.session"),
        "Edit's narrowed request reads only the guard's field `session`:\n{front}"
    );

    // SaveAll — the genuine whole-model + Msg-arg branch. Its request is an
    // EXPLICIT record covering every model field PLUS `tagStr`, never bare model.
    assert!(
        front.contains("\"/_rpc/SaveAll\""),
        "frontend must call the RPC boundary for the SaveAll server branch:\n{front}"
    );
    assert!(
        front.contains("tagStr = tagStr"),
        "SaveAll's whole-model request MUST carry the Msg arg `tagStr` (bare `model` drops it, so the backend Req decode fails with `missing field(s): tagStr`):\n{front}"
    );
    assert!(
        !front.contains("\"/_rpc/SaveAll\" model "),
        "SaveAll's request MUST NOT be bare `model` — the backend Req carries `tagStr` too:\n{front}"
    );

    // No unresolved `List any` in the generated wire types (the whole-model Req
    // symptom the Edit narrowing removes): the shared wire carries real element
    // types (`basket : List Int` on SaveAll's whole model, `id : Int` on Edit).
    assert!(
        !shared.contains(": List any") && !shared.contains(": Maybe any"),
        "generated Shared wire types must carry resolved element types, never `List any` / `Maybe any`:\n{shared}"
    );

    // Both projects build (Go-gated). Backend native, frontend wasm.
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&out);
        return;
    }
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .status()
        .expect("run sky build (backend)");
    assert!(
        backend_build.success(),
        "guard-wrapper backend must build natively"
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .status()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.success(),
        "guard-wrapper frontend must build to wasm"
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend build must stage a content-hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

// ─────────────────────────────────────────────────────────────────────────────
// PATTERN-2 — client-result perform (a server task whose result Msg is CLIENT-
// handled). `Upload` returns `Cmd.perform (saveBlob data) Saved` THROUGH a
// guard/HOF wrapper (`guard model (\_ -> …)`) — the shape the direct-tuple chain
// walk misses, so pattern-1 cannot settle it and, before this feature, the
// perform effect was DROPPED (bound `( m2, _ )`, saveBlob ran nowhere) and
// `Saved` never dispatched. Pattern-2: the `Upload` RPC RUNS `saveBlob` and
// answers with the task RESULT; the frontend's `AppliedUpload` dispatches
// `Saved result` client-side, so `Saved` stays a client arm.
// ─────────────────────────────────────────────────────────────────────────────

/// Generation gate (no toolchain needed). Asserts the four pattern-2 contracts:
///   1. no server effect (`saveBlob` / `persist` / `File.`) leaks into the client;
///   2. the result Msg `Saved` is NOT a wire branch (no `/_rpc/Saved`, no
///      `SavedReq`, no `AppliedSaved`) — it stays a CLIENT arm;
///   3. the whole `Result` value is carried (frontend dispatches
///      `update (Saved spaResult_) model`; the response codec is
///      `Codec.result …`), never a Req that decomposes it into `url`/`e`
///      binders (the `missing field(s): url` bug);
///   4. FAIL-CLOSED — `Stored`, whose own arm reaches a server effect
///      (`persist`), is NOT a client-result dispatch (no `update (Stored …)`
///      from an `AppliedStore` raw result) and `persist` never leaks.
#[test]
fn client_result_perform_wires_task_result_to_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            client_result_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on the client-result app"
    );

    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let backend = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();

    // The CODE only — the module doc-comment is copied verbatim and legitimately
    // names the effects, RPC routes, and Msgs, so the "must NOT contain" checks
    // run against the comment-stripped source.
    let strip_comments = |s: &str| -> String {
        s.lines()
            .map(|l| l.split("--").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let front_code = strip_comments(&front);
    let shared_code = strip_comments(&shared);

    // GATE 1: no server effect handed to the client.
    for needle in ["saveBlob", "persist", "File."] {
        assert!(
            !front_code.contains(needle),
            "SECURITY: frontend CODE must not contain the server effect `{needle}`:\n{front_code}"
        );
    }

    // GATE 2: `Saved` is NOT a wire branch — it stays a client arm.
    assert!(
        !front_code.contains("/_rpc/Saved"),
        "the client result Msg `Saved` must have NO RPC route:\n{front_code}"
    );
    assert!(
        !shared_code.contains("SavedReq") && !shared_code.contains("SavedResp"),
        "the client result Msg `Saved` must have NO `SavedReq`/`SavedResp` wire type:\n{shared_code}"
    );
    assert!(
        !front_code.contains("AppliedSaved"),
        "the client result Msg `Saved` must have NO `AppliedSaved` variant — it is not a wire branch:\n{front_code}"
    );
    // `Saved`'s own client arm survives verbatim (it runs in the wasm client).
    assert!(
        front.contains("Saved (Ok url) ->") && front.contains("Saved (Err e) ->"),
        "`Saved`'s client arms must be kept verbatim in the frontend `update`:\n{front}"
    );

    // GATE 3: the WHOLE `Result` value crosses and is dispatched — never
    // decomposed into `url`/`e` binders.
    assert!(
        front.contains("update (Saved spaResult_) model"),
        "the frontend `AppliedUpload` must dispatch `Saved` with the WHOLE result value:\n{front}"
    );
    assert!(
        shared.contains("result : List (Result Error String)")
            && shared.contains("SpaCodec_.result (SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error) SpaCodec_.string"),
        "the `Upload` response wire must carry the task RESULT as `result : List (Result Error String)` via `Codec.result`:\n{shared}"
    );
    // The backend RUNS the task and returns its result (never drops the perform).
    assert!(
        backend.contains("spaRunPerform_ cmd")
            && backend.contains("SpaFfi_.kernel \"Spa_runServerPerform\""),
        "the `Upload` backend handler must RUN the server task via `spaRunPerform_` and return its result:\n{backend}"
    );
    assert!(
        backend.contains("{ result = result }"),
        "the `Upload` backend handler must answer with the task result:\n{backend}"
    );

    // GATE 4: FAIL-CLOSED — `Stored` (its arm reaches `persist`) is NOT wired as a
    // client-result dispatch, and `persist` never leaks to the client. It is
    // handled by pattern-1 (server-internal, settled server-side) instead.
    assert!(
        !front_code.contains("update (Stored"),
        "FAIL-CLOSED: `Stored`, whose arm reaches a server effect, must NOT be a client-result dispatch:\n{front_code}"
    );
    assert!(
        !shared_code.contains("StoreResp =\n    { result"),
        "FAIL-CLOSED: `Store` must NOT get a client-result `result` response (its continuation reaches a server effect):\n{shared_code}"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Build gate — both trees compile (backend natively with the
/// `Spa_runServerPerform` kernel, frontend to wasm). Go-gated.
#[test]
fn client_result_both_trees_build() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            client_result_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .output()
        .expect("run sky build (backend)");
    assert!(
        backend_build.status.success(),
        "client-result backend must build natively:\n{}",
        String::from_utf8_lossy(&backend_build.stderr)
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .output()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.status.success(),
        "client-result frontend must build to wasm:\n{}",
        String::from_utf8_lossy(&frontend_build.stderr)
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend build must stage a content-hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// End-to-end behaviour gate. `POST /_rpc/Upload` must RUN `saveBlob` server-side
/// and answer with the task RESULT (`Ok "blob.txt"`), for the client to dispatch
/// `Saved`. Before this feature the perform was dropped, so the RPC answered with
/// an empty write-set and the upload silently did nothing. Builds + RUNS the
/// backend, then POSTs — Go-gated (needs the toolchain + curl).
#[test]
#[cfg(unix)]
fn client_result_e2e_post_upload_returns_task_result() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            client_result_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    let backend_dir = out.join("backend");
    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&backend_dir)
        .output()
        .expect("run sky build (backend)");
    assert!(
        backend_build.status.success(),
        "backend must build:\n{}",
        String::from_utf8_lossy(&backend_build.stderr)
    );

    let port = 8974u16;
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend build must produce sky-out/app");
    let log_path = backend_dir.join("server.log");
    let log = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .env("ENV", "production")
            .env("SKY_CONSOLE_AUTH", "off")
            .stdout(log.try_clone().unwrap())
            .stderr(log),
    )
    .expect("spawn the compiled backend");

    let ready = wait_for_listening_substr(&log_path, port, 120);
    if !ready {
        let _ = child.kill();
        let mut buf = String::new();
        use std::io::Read as _;
        let _ = std::fs::File::open(&log_path).and_then(|mut f| f.read_to_string(&mut buf));
        let _ = std::fs::remove_dir_all(&out);
        panic!("backend never reported listening on :{port}\nlog:\n{buf}");
    }

    // POST /_rpc/Upload with the value the page's Upload button sends. An
    // `Authorization` header exempts the call from the CSRF guard (the
    // documented API-client path); the response must carry the task RESULT
    // `Ok "blob.txt"`.
    let (mut tab, _) = SpaTab::open(port, "/", &split_dir_wire(&out));
    // A value the page never sends is refused before the arm runs (§30).
    let forged = tab.rpc(
        "Upload",
        "{\"data\":\"hello-blob\"}",
        &[("Authorization", "Bearer test")],
    );
    assert_eq!(forged.status, 400, "{forged:?}");
    assert!(
        !backend_dir.join("blob.txt").exists(),
        "the refused arm ran"
    );
    let a = tab.rpc(
        "Upload",
        "{\"data\":\"data:xyz\"}",
        &[("Authorization", "Bearer test")],
    );

    let blob = std::fs::read_to_string(backend_dir.join("blob.txt")).ok();

    child.kill();

    let body = a.body;
    assert!(
        body.contains("\"result\"") && body.contains("blob.txt"),
        "POST /_rpc/Upload must return the task RESULT (`result` = Ok \"blob.txt\"), was:\n{body}"
    );
    // The server task ran SERVER-side (never handed to the client).
    assert_eq!(
        blob.as_deref(),
        Some("data:xyz"),
        "saveBlob must have run server-side inside the RPC (blob.txt should carry the posted data)"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Guard-wrapped server-internal chaining (the shop-app `requireAdmin`
/// shape), end-to-end through the real `sky spa-split` generator.
///
/// `Trigger x -> guard model (\_ -> ( { model | busy = True }, Cmd.perform
/// (saveThing x) Saved ))` is a guard-wrapped SERVER branch whose all-server
/// continuation `Saved (Ok ref) -> guard model (\_ -> … File read …, Cmd.none )`
/// is also guard-wrapped. Before this change the chaining-ROOT detection walked
/// only the DIRECT tail tuple, so the guarded `Cmd.perform` was invisible: `Saved`
/// stayed a BROKEN wire branch (`missing field(s)` / `Result Error String vs
/// Error`). After: `Trigger` settles the chain server-side and `Saved` is pruned
/// from the wire, its narrow write-set (`note` + `log`) unioned into `Trigger`'s
/// response.
#[test]
fn spa_guarded_chain_settles_server_side_and_prunes_the_wire() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            guarded_chain_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on the guarded-chain app"
    );

    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let backend = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();

    // Strip line comments — the copied module doc-comment legitimately names the
    // effects, RPC routes, and Msgs.
    let strip_comments = |s: &str| -> String {
        s.lines()
            .map(|l| l.split("--").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let front_code = strip_comments(&front);
    let shared_code = strip_comments(&shared);

    // GATE 1: no server effect reaches the client.
    for needle in ["saveThing", "File."] {
        assert!(
            !front_code.contains(needle),
            "SECURITY: frontend CODE must not contain the server effect `{needle}`:\n{front_code}"
        );
    }

    // GATE 2: `Saved` is SERVER-INTERNAL — no wire route, no wire type, no Applied
    // variant, and it is not constructed anywhere in the frontend.
    assert!(
        !front_code.contains("/_rpc/Saved"),
        "server-internal `Saved` must have NO RPC route:\n{front_code}"
    );
    assert!(
        !shared_code.contains("SavedReq") && !shared_code.contains("SavedResp"),
        "server-internal `Saved` must have NO `SavedReq`/`SavedResp` wire type:\n{shared_code}"
    );
    assert!(
        !front_code.contains("AppliedSaved"),
        "server-internal `Saved` must have NO `AppliedSaved` variant:\n{front_code}"
    );
    assert!(
        !front_code.contains("Saved "),
        "server-internal `Saved` must not be constructed/handled in the frontend:\n{front_code}"
    );

    // GATE 3: the backend SETTLES the chain (never drops the perform) and answers
    // from the FINAL settled model, carrying the continuation's `note`/`log`.
    assert!(
        backend.contains("spaChainSettle_"),
        "the `Trigger` backend handler must settle the guarded Cmd.perform chain server-side:\n{backend}"
    );
    for field in ["mFinal.note", "mFinal.log", "mFinal.busy"] {
        assert!(
            backend.contains(field),
            "`Trigger`'s response must carry `{field}` from the settled chain's final model:\n{backend}"
        );
    }
    // The untouched field is never sent — the union stayed NARROW.
    assert!(
        !backend.contains("mFinal.count"),
        "`count` is written by NO arm in the chain — it must NOT be in `Trigger`'s response:\n{backend}"
    );

    // GATE 4: `Trigger` keeps its own wire branch (the client still triggers it).
    assert!(
        front.contains("/_rpc/Trigger"),
        "`Trigger` must keep its own RPC route in the frontend:\n{front}"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Build gate — both trees compile (backend natively with the chain-settle
/// kernel, frontend to wasm with `Saved` pruned). Go-gated.
#[test]
fn spa_guarded_chain_both_trees_build() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            guarded_chain_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .output()
        .expect("run sky build (backend)");
    assert!(
        backend_build.status.success(),
        "guarded-chain backend must build natively:\n{}",
        String::from_utf8_lossy(&backend_build.stderr)
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .output()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.status.success(),
        "guarded-chain frontend must build to wasm:\n{}",
        String::from_utf8_lossy(&frontend_build.stderr)
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend build must stage a content-hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// TRANSITIVE (multi-hop) server-internal chaining, end-to-end through the
/// generator. `Kick` -> `Fetched` (via the helper `record`) -> `SavedA` +
/// `LoggedB`: an all-server 3+-hop chain where the deep continuations live BEHIND
/// a `( model, cmd )`-returning helper. Every continuation must be pruned from the
/// wire (no `/_rpc/<Msg>` route, no `Applied<Msg>`, not constructed in the
/// frontend), and `Kick` keeps its own RPC route.
#[test]
fn spa_multihop_chain_prunes_every_transitive_continuation() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            multihop_chain_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(
        status.success(),
        "sky spa-split should succeed on the multi-hop app"
    );

    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();

    let strip_comments = |s: &str| -> String {
        s.lines()
            .map(|l| l.split("--").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let front_code = strip_comments(&front);
    let shared_code = strip_comments(&shared);

    // GATE 1: no server effect reaches the client.
    for needle in ["fetchThing", "saveA", "logB", "File.", "Log."] {
        assert!(
            !front_code.contains(needle),
            "SECURITY: frontend CODE must not contain the server effect `{needle}`:\n{front_code}"
        );
    }

    // GATE 2: every transitive continuation is SERVER-INTERNAL — no wire route,
    // no wire type, no Applied variant, not constructed in the frontend.
    for m in ["Fetched", "SavedA", "LoggedB"] {
        assert!(
            !front_code.contains(&format!("/_rpc/{m}")),
            "server-internal `{m}` must have NO RPC route:\n{front_code}"
        );
        assert!(
            !shared_code.contains(&format!("{m}Req")) && !shared_code.contains(&format!("{m}Resp")),
            "server-internal `{m}` must have NO `{m}Req`/`{m}Resp` wire type:\n{shared_code}"
        );
        assert!(
            !front_code.contains(&format!("Applied{m}")),
            "server-internal `{m}` must have NO `Applied{m}` variant:\n{front_code}"
        );
        assert!(
            !front_code.contains(&format!("{m} ")),
            "server-internal `{m}` must not be constructed/handled in the frontend:\n{front_code}"
        );
    }

    // GATE 3: `Kick` keeps its own RPC route (the client still triggers it).
    assert!(
        front.contains("/_rpc/Kick"),
        "`Kick` must keep its own RPC route in the frontend:\n{front}"
    );

    let _ = std::fs::remove_dir_all(&out);
}

/// Build gate — both trees compile with the transitive chain settled server-side
/// and every continuation pruned from the wasm frontend. Go-gated.
#[test]
fn spa_multihop_chain_both_trees_build() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);

    let status = Command::new(SKY)
        .args([
            "spa-split",
            multihop_chain_fixture_entry().to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");

    let backend_build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(out.join("backend"))
        .output()
        .expect("run sky build (backend)");
    assert!(
        backend_build.status.success(),
        "multi-hop backend must build natively:\n{}",
        String::from_utf8_lossy(&backend_build.stderr)
    );
    let frontend_build = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .output()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend_build.status.success(),
        "multi-hop frontend must build to wasm:\n{}",
        String::from_utf8_lossy(&frontend_build.stderr)
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "frontend build must stage a content-hashed main.<hash>.wasm"
    );

    let _ = std::fs::remove_dir_all(&out);
}

fn boot_setup_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-boot-setup")
}

/// BOOT-SETUP. A real app runs boot-time server setup in `main` BEFORE it starts
/// the app — `main = let dir = "data"; _ = Task.run (File.mkdirAll dir); _ =
/// Task.run (setupThing ()) in App.run app` — where the setup reaches `File`/`Db`
/// (server effects). The App→Spa synthesis used to DROP the whole `let`-prefix,
/// so the generated backend `main` was a bare `Server.listen …` that never
/// created the schema; every request then read a missing table.
///
/// The fix captures the boot-setup bindings into a server-tainted
/// `spaBootSetup_` binding, RUNS it in the BACKEND `main` before `Server.listen`,
/// and keeps it OUT of the wasm frontend. This proves:
///   1. the synthesised entry carries `spaBootSetup_` (with `setupThing` +
///      the named `dir` binding preserved, in order);
///   2. the BACKEND `main` forces `spaBootSetup_` BEFORE `Server.listen`;
///   3. the FRONTEND does NOT reference `setupThing` / the server effect;
///   4. (Go-gated) both legs build.
#[test]
fn web_app_boot_setup_runs_in_backend_main_not_frontend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&boot_setup_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // 1. The synthesised entry carries the boot setup verbatim: the named `dir`
    // binding, the `File.mkdirAll dir` effect, and the `setupThing ()` call all
    // survive inside a `spaBootSetup_` binding.
    let synth = std::fs::read_to_string(proj.join(".skyapp/web-app/src/Main.sky"))
        .expect("synthesised web-app entry must exist");
    assert!(
        synth.contains("spaBootSetup_"),
        "boot setup must be captured into a `spaBootSetup_` binding:\n{synth}"
    );
    assert!(
        synth.contains("dir = \"data\"")
            && synth.contains("File.mkdirAll dir")
            && synth.contains("setupThing ()"),
        "the boot-setup bindings (named `dir`, `File.mkdirAll dir`, `setupThing ()`) must be preserved in order:\n{synth}"
    );

    // Synthesis + the split's type-check passed (this line prints only after
    // `generate` type-checks clean).
    assert!(
        log.contains("client/server split"),
        "the split must run (synthesis + type-check passed):\n{log}"
    );

    // 2. The BACKEND `main` runs the boot setup BEFORE `Server.listen`. Before
    // the fix the backend `main` was a bare `Server.listen …` with no setup.
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .expect("generated backend entry must exist");
    // `setupThing` (the schema effect) is carried into the backend.
    assert!(
        back.contains("setupThing"),
        "backend must carry the boot-setup effect `setupThing`:\n{back}"
    );
    // The backend `main` runs `spaBootSetup_` as its first boot task, and it
    // appears BEFORE the `Server.listen` call (so setup runs first). It is a
    // task in the boot sequence, not a `_ =` let forcing, so a failed setup
    // stops start-up (v0.29.2 sixth Judge).
    let boot_at = back.find("SpaTask_.sequence [ spaBootSetup_,");
    // v0.27.0: `main` listens through `spaListen_` after its boot tasks.
    let listen_at = back
        .find("main =")
        .and_then(|m| back[m..].find("spaListen_").map(|i| m + i));
    assert!(
        boot_at.is_some(),
        "backend `main` must run `spaBootSetup_` first in its boot sequence:\n{back}"
    );
    match (boot_at, listen_at) {
        (Some(b), Some(l)) => assert!(
            b < l,
            "backend must run the boot setup BEFORE `Server.listen`:\n{back}"
        ),
        _ => panic!(
            "backend `main` must both force `spaBootSetup_` and call `Server.listen`:\n{back}"
        ),
    }

    // 3. The FRONTEND must NOT reference the server effect. `setupThing`,
    // `spaBootSetup_`, and the `Db.`/`File.`/`System.` kernels are server-tainted.
    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");
    for needle in [
        "setupThing",
        "spaBootSetup_",
        "File.mkdirAll",
        "Db.",
        "System.",
    ] {
        assert!(
            !front.contains(needle),
            "SECURITY LEAK: frontend/src/Main.sky contains `{needle}`:\n{front}"
        );
    }

    // 4. Both legs build (Go-gated).
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "BOOT-SETUP: --target web:app must build end-to-end:\n{log}"
    );
    assert!(
        proj.join(".skyapp/web-app/.split/backend/sky-out/app")
            .is_file(),
        "backend binary must be built:\n{log}"
    );
    assert!(
        dist_has_wasm(&proj.join(".skyapp/web-app/.split/frontend/dist")),
        "frontend wasm must be staged:\n{log}"
    );

    let _ = std::fs::remove_dir_all(&proj);
}

/// BOOT-SETUP on a fully client-local app (v0.29.2). With no server branch the
/// split builds a static-only backend, which copied none of the app's decls
/// and so dropped the `spaBootSetup_` binding in silence: a schema creation or
/// a seed in `main` never ran under `--target web:app`. The backend now keeps
/// the boot setup and forces it before it listens, whatever `update` does.
#[test]
fn web_app_boot_setup_runs_in_backend_main_when_update_is_client_local() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app(
        "boot-local",
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Log exposing (println)
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    { count : Int }


type Msg
    = Increment


init : a -> ( Model, Cmd Msg )
init _ =
    ( { count = 0 }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Increment ->
            ( { model | count = model.count + 1 }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.button [] { onPress = Just Increment, label = Ui.text "inc" }


app =
    App.app { init = init, update = update, view = view, subscriptions = \_ -> Sub.none }
        |> App.withNotFound ()


main =
    let
        _ =
            println "BOOT-SETUP-RAN"
    in
    App.run app
"#,
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|e| panic!("generated backend entry must exist ({e}):\n{log}"));
    assert!(
        back.contains("spaBootSetup_ =") && back.contains("BOOT-SETUP-RAN"),
        "a client-local app's backend must carry the boot setup:\n{back}"
    );
    // The first boot task, so a failed setup stops start-up (v0.29.2 sixth
    // Judge).
    let boot_at = back.find("SpaTask_.sequence [ spaBootSetup_,");
    let listen_at = back
        .find("main =")
        .and_then(|m| back[m..].find("spaListen_").map(|i| m + i));
    match (boot_at, listen_at) {
        (Some(b), Some(l)) => assert!(b < l, "boot setup must run before listen:\n{back}"),
        _ => panic!("backend `main` must run `spaBootSetup_` first, then listen:\n{back}"),
    }
    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");
    assert!(
        !front.contains("spaBootSetup_") && !front.contains("BOOT-SETUP-RAN"),
        "the boot setup must stay out of the wasm frontend:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(
            output.status.success(),
            "a client-local app with a boot setup must build under web:app:\n{log}"
        );
        // And it runs: the built backend prints the setup's line before it
        // listens. Port 0 asks for a free port. It stops as soon as the line shows.
        let backend = proj.join(".skyapp/web-app/.split/backend");
        let mut child = Command::new(backend.join("sky-out/app"))
            .current_dir(&backend)
            .env("PORT", "0")
            .env("SKY_LIVE_PORT", "0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the backend");
        let mut out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 4096];
            let mut seen = String::new();
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                if seen.contains("BOOT-SETUP-RAN") {
                    let _ = tx.send(seen.clone());
                    return;
                }
            }
            let _ = tx.send(seen);
        });
        let seen = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_default();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            seen.contains("BOOT-SETUP-RAN"),
            "the backend never ran the boot setup:\n{seen}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A `Std.App` entry with `update` client-local and the given `main`.
fn chained_main_app(main_src: &str) -> String {
    format!(
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Task as Task
import Std.App as App
import Std.Cmd as Cmd
import Std.Log exposing (println)
import Std.Sub as Sub
import Std.Ui as Ui exposing (Element)


type alias Model =
    {{ count : Int }}


type Msg
    = Increment


init : a -> ( Model, Cmd Msg )
init _ =
    ( {{ count = 0 }}, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Increment ->
            ( {{ model | count = model.count + 1 }}, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.button [] {{ onPress = Just Increment, label = Ui.text "inc" }}


app =
    App.app {{ init = init, update = update, view = view, subscriptions = \_ -> Sub.none }}
        |> App.withNotFound ()


{main_src}"#
    )
}

/// BOOT-SETUP through a Task chain (v0.29.2). `main` written as
/// `setup |> Task.andThen (\_ -> App.run app)` lost its setup under
/// `--target web:app`: the synthesis carried only a `let _ = …` prefix, so the
/// chained setup (a schema, a seed) never ran on the server, in silence. The
/// chain's setup is now carried into `spaBootSetup_` with the `let` prefix,
/// and the built backend runs both, in order, before it listens.
#[test]
fn web_app_chained_main_setup_runs_in_backend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app(
        "boot-chain",
        &chained_main_app(
            r#"main =
    let
        _ =
            println "BOOT-LET-RAN"
    in
    println "BOOT-CHAIN-RAN"
        |> Task.andThen (\_ -> println "BOOT-CHAIN-TWO")
        |> Task.andThen (\_ -> App.run app)
"#,
        ),
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|e| panic!("generated backend entry must exist ({e}):\n{log}"));
    assert!(
        back.contains("BOOT-LET-RAN")
            && back.contains("BOOT-CHAIN-RAN")
            && back.contains("BOOT-CHAIN-TWO"),
        "the backend must carry the let prefix AND the chained setup:\n{back}"
    );
    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");
    assert!(
        !front.contains("BOOT-CHAIN-RAN"),
        "the chained setup must stay out of the wasm frontend:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(
            output.status.success(),
            "a chained-main app must build under web:app:\n{log}"
        );
        let backend = proj.join(".skyapp/web-app/.split/backend");
        let mut child = Command::new(backend.join("sky-out/app"))
            .current_dir(&backend)
            .env("PORT", "0")
            .env("SKY_LIVE_PORT", "0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the backend");
        let mut out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 4096];
            let mut seen = String::new();
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                if seen.contains("BOOT-CHAIN-TWO") {
                    let _ = tx.send(seen.clone());
                    return;
                }
            }
            let _ = tx.send(seen);
        });
        let seen = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_default();
        let _ = child.kill();
        let _ = child.wait();
        let (a, b, c) = (
            seen.find("BOOT-LET-RAN"),
            seen.find("BOOT-CHAIN-RAN"),
            seen.find("BOOT-CHAIN-TWO"),
        );
        assert!(
            matches!((a, b, c), (Some(a), Some(b), Some(c)) if a < b && b < c),
            "the backend must run the let prefix, then the chain, in order:\n{seen}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A FAILED chained setup stops the `web:app` backend (v0.29.2 sixth Judge).
/// `main = setup |> Task.andThen (\_ -> App.run app)` with a setup that fails
/// exits 1 with the error on `--target web` and never listens. Under
/// `--target web:app` the backend forced the carried setup with
/// `let _ = spaBootSetup_`, which drops an `Err`: it logged nothing, listened
/// and served `GET /` 200 on a database whose schema step had failed. The
/// carried setup now runs first in the backend's boot sequence, where an Err
/// stops start-up: the backend exits non-zero, logs the error and never
/// prints its `listening` line.
#[test]
fn web_app_failed_chained_setup_stops_the_backend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let src = chained_main_app(
        r#"main =
    println "BOOT-SETUP-RAN"
        |> Task.andThen (\_ -> Task.fail (Error.io "BOOT-SETUP-FAILED"))
        |> Task.andThen (\_ -> App.run app)
"#,
    )
    .replace(
        "import Sky.Core.Task as Task\n",
        "import Sky.Core.Task as Task\nimport Sky.Core.Error as Error\n",
    );
    let proj = scratch_std_app("boot-chain-fails", &src);
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|e| panic!("generated backend entry must exist ({e}):\n{log}"));
    // The setup is a boot TASK (whose Err stops start-up), never a `_ =` let
    // forcing (which drops it).
    assert!(
        !back.contains("_ =\n            spaBootSetup_"),
        "the backend must not force the setup with `let _ =`, which drops its Err:\n{back}"
    );
    assert!(
        back.contains("SpaTask_.sequence [ spaBootSetup_,"),
        "the setup must run first in the boot sequence:\n{back}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "the app must build under web:app:\n{log}"
    );
    let backend = proj.join(".skyapp/web-app/.split/backend");
    let mut child = Command::new(backend.join("sky-out/app"))
        .current_dir(&backend)
        .env("PORT", "0")
        .env("SKY_LIVE_PORT", "0")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start the backend");
    let (tx, rx) = std::sync::mpsc::channel();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        let _ = tx2.send(s);
    });
    // The backend must EXIT by itself. A backend that listens never closes
    // its pipes, so the deadline is the failure.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().expect("poll the backend") {
            break Some(s);
        }
        if std::time::Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let mut seen = String::new();
    for _ in 0..2 {
        seen.push_str(
            &rx.recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_default(),
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
    let status = status.unwrap_or_else(|| {
        panic!("the backend kept running after its setup failed (it must exit):\n{seen}")
    });
    assert!(
        !status.success(),
        "a failed setup must stop the backend with a non-zero exit:\n{seen}"
    );
    assert!(
        seen.contains("BOOT-SETUP-RAN") && seen.contains("BOOT-SETUP-FAILED"),
        "the backend must run the setup and log its error:\n{seen}"
    );
    assert!(
        !seen.contains("listening"),
        "the backend must never listen after a failed setup:\n{seen}"
    );
}

/// Build `main_src` under `--target web:app`, assert the backend carries the
/// setup `marker` and the frontend does not, and (with Go) that the built
/// backend prints `marker` when it starts.
fn assert_web_app_carries_setup(name: &str, main_src: &str, marker: &str) {
    let proj = scratch_std_app(name, &chained_main_app(main_src));
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !log.contains("defect in Sky") && !log.contains("Undefined name"),
        "the build must not fail with an internal error:\n{log}"
    );
    let back = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|e| panic!("generated backend entry must exist ({e}):\n{log}"));
    assert!(
        back.contains(marker),
        "the backend must carry the setup:\n{back}"
    );
    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");
    assert!(
        !front.contains(marker),
        "the setup must stay out of the wasm frontend:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(
            output.status.success(),
            "the app must build under web:app:\n{log}"
        );
        let backend = proj.join(".skyapp/web-app/.split/backend");
        let mut child = Command::new(backend.join("sky-out/app"))
            .current_dir(&backend)
            .env("PORT", "0")
            .env("SKY_LIVE_PORT", "0")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the backend");
        let mut out = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let want = marker.to_string();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 4096];
            let mut seen = String::new();
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                seen.push_str(&String::from_utf8_lossy(&buf[..n]));
                if seen.contains(&want) {
                    break;
                }
            }
            let _ = tx.send(seen);
        });
        let seen = rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap_or_default();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            seen.contains(marker),
            "the backend never ran the setup:\n{seen}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// `App.run` reached outside `main` (v0.29.2 Judge gap): `main = start` with
/// `start = setup |> Task.andThen (\_ -> App.run app)` failed with "Undefined
/// name: app … this is a defect in Sky". The zero-parameter binding is now
/// followed, its setup carried, and the binding dropped with `main`.
#[test]
fn web_app_main_through_a_zero_arg_binding_carries_its_setup() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    assert_web_app_carries_setup(
        "boot-start",
        r#"setup =
    println "BOOT-START-RAN"


main =
    start


start =
    setup |> Task.andThen (\_ -> App.run app)
"#,
        "BOOT-START-RAN",
    );
}

/// The named continuation: `main = setup |> Task.andThen runIt` with
/// `runIt _ = App.run app` failed the same way. It now carries `setup`.
#[test]
fn web_app_main_with_a_named_continuation_carries_its_setup() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    assert_web_app_carries_setup(
        "boot-runit",
        r#"runIt _ =
    App.run app


main =
    println "BOOT-RUNIT-RAN" |> Task.andThen runIt
"#,
        "BOOT-RUNIT-RAN",
    );
}

/// The two forms together (v0.29.2 second Judge, gap 3): `main = start`
/// with `start = setup |> Task.andThen runIt` and `runIt _ = App.run app` was
/// refused, although the refusal lists `main = start` over either form.
#[test]
fn web_app_main_through_a_binding_with_a_named_continuation_carries_its_setup() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    assert_web_app_carries_setup(
        "boot-start-runit",
        r#"setup =
    println "BOOT-START-RUNIT-RAN"


start =
    setup |> Task.andThen runIt


runIt _ =
    App.run app


main =
    start
"#,
        "BOOT-START-RUNIT-RAN",
    );
}

/// An `App.run` reached any other way (here a helper that `main` does not
/// use as a continuation) is refused with the forms that carry, never the
/// internal "defect in Sky" error.
#[test]
fn web_app_run_outside_a_carried_form_is_refused_clearly() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app(
        "boot-other",
        &chained_main_app(
            r#"runIt n =
    App.run app |> Task.map (\_ -> n)


main =
    println "X" |> Task.andThen (\_ -> runIt 1)
"#,
        ),
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "the build must fail:\n{log}");
    assert!(
        !log.contains("defect in Sky") && log.contains("Task.andThen runIt"),
        "the refusal must name the forms that carry:\n{log}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A `main` whose `App.run` sits inside an expression the build cannot split
/// (here a `Task.map` around it) is REFUSED under `--target web:app`, naming
/// the forms that carry, never built with the surrounding work dropped.
#[test]
fn web_app_uncarriable_main_around_run_is_refused() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app(
        "boot-refuse",
        &chained_main_app(
            r#"main =
    println "BOOT-SETUP"
        |> Task.andThen (\_ -> App.run app |> Task.map (\_ -> ()))
"#,
        ),
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "an uncarriable main must fail the web:app build:\n{log}"
    );
    assert!(
        log.contains("Task.andThen (\\_ -> App.run app)"),
        "the refusal must name the form that carries:\n{log}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

fn sub_auth_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-sub-auth")
}

/// One curl request with explicit headers. Returns (status, raw response
/// headers, body). `max_time` bounds a streaming response (SSE): curl then
/// exits on its timer with the status it already received.
fn curl_req(
    port: u16,
    method: &str,
    path: &str,
    headers: &[&str],
    body: Option<&str>,
    max_time: &str,
) -> (u32, String, String) {
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut args: Vec<String> = vec![
        "-s".into(),
        "-D".into(),
        "-".into(),
        "--max-time".into(),
        max_time.into(),
        "-X".into(),
        method.into(),
    ];
    for h in headers {
        args.push("-H".into());
        args.push((*h).to_string());
    }
    if let Some(b) = body {
        args.push("--data-binary".into());
        args.push(b.into());
    }
    args.push(url);
    let out = Command::new("curl").args(&args).output().expect("run curl");
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let (head, rest) = match s.find("\r\n\r\n") {
        Some(i) => (s[..i].to_string(), s[i + 4..].to_string()),
        None => (s.clone(), String::new()),
    };
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u32>().ok())
        .unwrap_or(0);
    (status, head, rest)
}

/// SECURITY (v0.27 Phase 1B). Under `--target web:app`:
///
///   * every `/_rpc/<Msg>` and `/_rpc/__spaSignOut` is a `Server.rpc` route: a
///     CORS-simple `text/plain` POST from a foreign Origin (sent by a browser
///     without a preflight, with the victim's `sky_sid` attached) is refused
///     with 403 BEFORE the handler runs, while a same-origin JSON POST works;
///   * `GET /_sky/sub?topic=…` streams a topic only when the app's own
///     `subscriptions`, run on the model rebuilt from the VERIFIED cookie,
///     names it. No cookie: "public" only. u1's cookie: "user:u1", never
///     "user:u2".
///
/// Emission is asserted without Go; the live probes are Go-gated.
#[test]
#[cfg(unix)]
fn spa_rpc_origin_guard_and_sub_topic_authorisation() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&sub_auth_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-sub-auth fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let backend = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/src/Main.sky"))
        .unwrap_or_else(|e| panic!("generated backend entry must exist ({e}):\n{log}"));
    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
            .expect("generated frontend entry must exist");

    for route in [
        "SpaServer_.rpc \"POST /_rpc/LogIn\" logInHandler",
        "SpaServer_.rpc \"POST /_rpc/Post\" postHandler",
        "SpaServer_.rpc \"POST /_rpc/__spaSignOut\" spaSignOutHandler",
    ] {
        assert!(backend.contains(route), "missing `{route}`:\n{backend}");
    }
    assert!(
        !backend.contains("SpaServer_.api \"POST /_rpc/"),
        "no /_rpc route may stay a CSRF-exempt Server.api route:\n{backend}"
    );
    // The synthesis carries `subscriptions` as `spaSubscriptions_`; the sub
    // handler runs it on the verified session model.
    assert!(
        backend
            .contains("if spaSubAllowsTopic_ (spaSubscriptions_ (spaSubModel_ req)) topic_ then"),
        "the sub handler must authorise against spaSubscriptions_:\n{backend}"
    );
    assert!(
        backend.contains("{ base | session = verifiedSession_ req_ base.session }"),
        "the sub model must take the session from the verified cookie:\n{backend}"
    );
    assert!(
        !frontend.contains("spaSubscriptions_"),
        "spaSubscriptions_ is backend-only and must not reach the wasm client:\n{frontend}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "spa-sub-auth: --target web:app must build end-to-end:\n{log}"
    );
    let backend_dir = proj.join(".skyapp/web-app/.split/backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");

    let port = 8983u16;
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .env(
                "SKY_SPA_SESSION_SECRET",
                "0123456789abcdef0123456789abcdef0123456789",
            )
            .env_remove("SKY_PUBLIC_URL")
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-sub-auth backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-sub-auth backend never reported listening on :{port}");
    }
    // The app has a guard (v0.33.0), so every request carries the read-set the
    // guard needs: `session`, which the backend replaces with the verified cookie.

    // (1) the live probe that found the defect: text/plain + foreign Origin.
    let forged = curl_req(
        port,
        "POST",
        "/_rpc/LogIn",
        &["Content-Type: text/plain", "Origin: https://evil.example"],
        Some(r#"{"session":null,"uid":"u1"}"#),
        "5",
    );
    let last_after_forge =
        std::fs::read_to_string(backend_dir.join("last.txt")).unwrap_or_default();
    // (2) foreign Origin with JSON: still refused.
    let foreign_json = curl_req(
        port,
        "POST",
        "/_rpc/LogIn",
        &[
            "Content-Type: application/json",
            "Origin: https://evil.example",
            "Sec-Fetch-Site: cross-site",
        ],
        Some(r#"{"session":null,"uid":"u1"}"#),
        "5",
    );
    // (3) same-origin JSON from the page (its Log in button): works and signs
    // the cookie.
    let mut tab = open_tab(&proj, port, "/");
    let origin = format!("http://127.0.0.1:{port}");
    let a = tab.rpc(
        "LogIn",
        r#"{"session":null,"uid":"u1"}"#,
        &[("Origin", &origin), ("Sec-Fetch-Site", "same-origin")],
    );
    let login = (a.status, a.head(), a.body);
    let cookie = Some(tab.cookie.clone()).filter(|c| c.starts_with("sky_spa="));
    let ck = format!("Cookie: {}", cookie.clone().unwrap_or_default());
    // (4) the sub endpoint.
    let pub_anon = curl_req(port, "GET", "/_sky/sub?topic=public", &[], None, "2");
    let u1_anon = curl_req(port, "GET", "/_sky/sub?topic=user:u1", &[], None, "2");
    let u1_cookie = curl_req(port, "GET", "/_sky/sub?topic=user:u1", &[&ck], None, "2");
    let u2_cookie = curl_req(port, "GET", "/_sky/sub?topic=user:u2", &[&ck], None, "2");
    let empty_topic = curl_req(port, "GET", "/_sky/sub", &[&ck], None, "2");

    child.kill();
    let _ = std::fs::remove_dir_all(&proj);

    assert_eq!(
        forged.0, 403,
        "text/plain + foreign Origin must be refused before the handler: {forged:?}"
    );
    assert_eq!(
        last_after_forge, "",
        "the refused RPC must not run the effect, last.txt was {last_after_forge:?}"
    );
    assert_eq!(foreign_json.0, 403, "foreign Origin JSON: {foreign_json:?}");
    assert_eq!(login.0, 200, "same-origin JSON LogIn must work: {login:?}");
    assert!(
        cookie.is_some(),
        "LogIn must sign a sky_sid cookie: {login:?}"
    );
    assert_eq!(
        pub_anon.0, 200,
        "\"public\" streams without a session: {pub_anon:?}"
    );
    assert!(
        pub_anon
            .1
            .to_ascii_lowercase()
            .contains("text/event-stream"),
        "an authorised topic streams SSE: {pub_anon:?}"
    );
    assert_eq!(
        u1_anon.0, 403,
        "user:u1 without a session must be refused: {u1_anon:?}"
    );
    assert_eq!(
        u1_cookie.0, 200,
        "u1's cookie streams user:u1: {u1_cookie:?}"
    );
    assert_eq!(
        u2_cookie.0, 403,
        "u1's cookie must not stream user:u2: {u2_cookie:?}"
    );
    assert_eq!(
        empty_topic.0, 403,
        "an empty topic is refused: {empty_topic:?}"
    );
}

fn spa_arm_patterns_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-arm-patterns")
}

/// A port nothing listens on.
fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_for_log(path: &std::path::Path, needle: &str, tries: u32) -> bool {
    for _ in 0..tries {
        if std::fs::read_to_string(path).is_ok_and(|s| s.contains(needle)) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    false
}

/// `curl` GET with a cookie jar (read and written).
fn curl_get_jar(port: u16, path: &str, jar: &std::path::Path) -> String {
    let out = Command::new("curl")
        .args(["-s", "--max-time", "30", "-b"])
        .arg(jar)
        .arg("-c")
        .arg(jar)
        .arg(format!("http://127.0.0.1:{port}{path}"))
        .output()
        .expect("curl GET");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Dispatch the Sky.Live handler `hid` (a button's `onPress`), as the browser
/// does; returns the HTTP status.
fn live_event(port: u16, jar: &std::path::Path, hid: &str) -> String {
    let jar_text = std::fs::read_to_string(jar).unwrap_or_default();
    let csrf = jar_text
        .lines()
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            (cols.len() >= 7 && cols[5] == "__sky_csrf").then(|| cols[6].to_string())
        })
        .last()
        .unwrap_or_default();
    let body = format!("{{\"sessionId\":\"\",\"msg\":\"\",\"args\":[],\"handlerId\":\"{hid}\"}}");
    let out = Command::new("curl")
        .args([
            "-s",
            "--max-time",
            "30",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("X-Sky-Csrf: {csrf}"),
            "-X",
            "POST",
            "-d",
            &body,
            "-b",
        ])
        .arg(jar)
        .arg(format!("http://127.0.0.1:{port}/_sky/event"))
        .output()
        .expect("curl POST event");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Every `data-sky-hid` in the page, in document order.
fn handler_ids(body: &str) -> Vec<String> {
    body.split("data-sky-hid=\"")
        .skip(1)
        .filter_map(|r| r.split('"').next().map(str::to_string))
        .collect()
}

/// The `STATUS=…|` text the fixture's view renders.
fn rendered_status(body: &str) -> Option<String> {
    let rest = &body[body.find("STATUS=")? + "STATUS=".len()..];
    Some(rest[..rest.find('|')?].to_string())
}

/// Server branches that match inside their Msg arguments (v0.27.0). Before,
/// the split rebuilt a server arm's Msg from the names the arm binds, so an arm
/// such as `Report (Ok line)` produced a backend that did not compile, and the
/// split then refused it. The fixture's `update` has a server arm of every
/// pattern shape — a nested constructor, Int and String literals, a tuple, a
/// record, an `as` binding and a wildcard — with client and server arms of one
/// constructor mixed.
///
/// The same source is built twice: as a Sky.Live app (`sky build`, the
/// monolithic reference, where every arm runs on the server) and as a split
/// Sky.Spa app (`sky build --target web:app`: backend + wasm client). Each
/// message is dispatched to the Live app through its button and sent to the
/// split backend over `POST /_rpc/<Msg>` with the whole argument (what the
/// client sends from the arm's positional pattern); the model each returns must
/// agree. A server arm's status carries the tag the server reads from its
/// environment, and `Any _` also chains a logged command (an `ARM …` line),
/// which must run in both. `Named
/// "guest"` is a CLIENT arm placed before the server arm `Named other`: the
/// backend reaches it too when sent the message, which proves the backend keeps
/// `case` order (the first matching arm wins), as it must for the client's
/// routing to be sound.
#[test]
#[cfg(unix)]
fn server_arms_that_match_inside_their_msg_arguments_behave_as_the_live_app() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_arm_patterns_fixture_dir(), &proj);

    let split = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let split_log = format!(
        "{}{}",
        String::from_utf8_lossy(&split.stdout),
        String::from_utf8_lossy(&split.stderr)
    );
    let split_dir = proj.join(".skyapp/web-app/.split");
    let front = std::fs::read_to_string(split_dir.join("frontend/src/Main.sky"))
        .unwrap_or_else(|_| panic!("the frontend entry must be generated:\n{split_log}"));
    for want in [
        "Report ((Ok line) as spaArg0_) ->",
        "Pick (0 as spaArg0_) ->",
        "Named (\"admin\" as spaArg0_) ->",
        "Pair (( 0, s ) as spaArg0_) ->",
        "Take ({ id, label } as spaArg0_) ->",
        "Wrap (((Just n) as whole) as spaArg0_) ->",
        "Any (_ as spaArg0_) ->",
        "Named \"guest\" ->",
    ] {
        assert!(front.contains(want), "client arm `{want}`:\n{front}");
    }

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        split.status.success(),
        "the web:app build failed:\n{split_log}"
    );
    assert!(
        dist_has_wasm(&split_dir.join("frontend/dist")),
        "the wasm client must be built:\n{split_log}"
    );
    let live = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build (Sky.Live)");
    assert!(
        live.status.success(),
        "the Sky.Live build failed:\n{}{}",
        String::from_utf8_lossy(&live.stdout),
        String::from_utf8_lossy(&live.stderr)
    );

    // The monolithic Sky.Live app.
    let live_port = free_port();
    let live_log = proj.join("live.log");
    let live_child = ChildGroup::spawn(
        Command::new(proj.join("sky-out/app"))
            .current_dir(&proj)
            .env("SKY_LIVE_PORT", live_port.to_string())
            .env("PORT", live_port.to_string())
            .env("SKY_ARM_TAG", "srv")
            .env_remove("SKY_LIVE_STORE")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&live_log).unwrap())
            .stderr(std::fs::File::create(proj.join("live.err")).unwrap()),
    )
    .expect("start the Sky.Live app");
    assert!(
        wait_for_log(&live_log, &format!("listening on :{live_port}"), 120),
        "the Sky.Live app did not start:\n{}",
        std::fs::read_to_string(&live_log).unwrap_or_default()
    );
    // The split backend.
    let back_port = free_port();
    let back_dir = split_dir.join("backend");
    let back_log = back_dir.join("server.log");
    let back_child = ChildGroup::spawn(
        Command::new(back_dir.join("sky-out/app"))
            .current_dir(&back_dir)
            .env("PORT", back_port.to_string())
            .env("SKY_ARM_TAG", "srv")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&back_log).unwrap())
            .stderr(std::fs::File::create(back_dir.join("server.err")).unwrap()),
    )
    .expect("start the split backend");
    assert!(
        wait_for_spa_backend(&back_log, 120),
        "the split backend did not start:\n{}",
        std::fs::read_to_string(&back_log).unwrap_or_default()
    );

    // (button index in the view, constructor, the whole argument as JSON, the
    // status the arm sets, the server effect's log line or "" for none).
    // A server arm's status starts with the `SKY_ARM_TAG` the server process
    // reads ("srv"); a client arm's does not.
    let cases: [(usize, &str, &str, &str, &str); 11] = [
        (0, "Report", r#"["Ok","a"]"#, "srv report a", ""),
        (1, "Pick", "0", "srv pick zero", ""),
        (2, "Pick", "7", "srv pick 7", ""),
        (3, "Named", r#""admin""#, "srv named admin", ""),
        (4, "Named", r#""guest""#, "named guest", ""),
        (5, "Named", r#""bob""#, "srv named bob", ""),
        (6, "Pair", r#"{"0":0,"1":"x"}"#, "srv pair zero x", ""),
        (7, "Take", r#"{"id":3,"label":"l"}"#, "srv take 3 l", ""),
        (8, "Wrap", "5", "srv wrap 5 5", ""),
        (9, "Any", "null", "srv any", "ARM any"),
        (10, "Any", "1", "srv any", "ARM any"),
    ];
    let jar = proj.join("jar.txt");
    let mut failures = Vec::new();
    for (i, ctor, arg, want, effect) in cases {
        // The monolith: press the case's button, then read the rendered status.
        let live_before = std::fs::read_to_string(&live_log).unwrap_or_default();
        let page = curl_get_jar(live_port, "/", &jar);
        let hids = handler_ids(&page);
        let live_status = match hids.get(i) {
            Some(hid) => {
                let code = live_event(live_port, &jar, hid);
                assert_eq!(code, "200", "Live event for case {i} ({ctor})");
                rendered_status(&curl_get_jar(live_port, "/", &jar))
            }
            None => None,
        };
        let live_effect = arm_line_after(&live_log, live_before.len(), !effect.is_empty());
        // The split: the whole argument over the RPC.
        let before = std::fs::read_to_string(&back_log).unwrap_or_default();
        let posted = curl_post_status_body(
            back_port,
            &format!("/_rpc/{ctor}"),
            &format!("{{\"status\":\"ready\",\"spaArg0_\":{arg}}}"),
        );
        let rpc_effect = arm_line_after(&back_log, before.len(), !effect.is_empty());
        let rpc_status = posted.as_ref().and_then(|(code, body)| {
            (*code == 200)
                .then(|| serde_json::from_str::<serde_json::Value>(body).ok())
                .flatten()
                .and_then(|v| v["status"].as_str().map(str::to_string))
        });
        if live_status.as_deref() != Some(want) || rpc_status.as_deref() != Some(want) {
            failures.push(format!(
                "case {i} {ctor} {arg}: Live rendered {live_status:?}, the split RPC answered \
                 {rpc_status:?} ({posted:?}); both must be {want:?}"
            ));
        }
        if rpc_effect != effect || live_effect != effect {
            failures.push(format!(
                "case {i} {ctor} {arg}: the server effect must be {effect:?} in both: the \
                 backend logged {rpc_effect:?}, the Live app {live_effect:?}"
            ));
        }
    }
    drop(live_child);
    drop(back_child);
    let _ = std::fs::remove_dir_all(&proj);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ── Msg order: async and hold RPCs (docs/skyspa/overview.md, "Msg order and
// server calls"; runtime-go/rt/spa_rpcqueue.go) ──────────────────────────────

fn named_fixture_entry(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
        .join("src/Main.sky")
}

/// Run `sky spa-split` on a named fixture; returns (frontend, backend) sources.
fn split_named(name: &str) -> (String, String) {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);
    let res = Command::new(SKY)
        .args([
            "spa-split",
            named_fixture_entry(name).to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        res.status.success(),
        "sky spa-split {name} failed:\n{}{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    (front, back)
}

/// The two downstream repro shapes (a timer that starts a call only when none
/// runs; a client arm that spends a Noise state during a slow RPC) and two
/// independent slow calls. Each server arm writes nothing itself and performs
/// a server task into a CLIENT arm, so each is an ASYNC RPC (`Spa.rpc`, no
/// hold) whose result Msg runs in the client when it arrives. Before v0.27.0
/// `Call` → `Answered` settled on the server as a chain (from the send-time
/// model) and the client replayed the ticks after the result.
#[test]
fn rpc_order_fixture_sends_async_rpcs_whose_results_run_in_the_client() {
    let (front, back) = split_named("spa-rpc-order");
    for ctor in ["slow", "call", "slowA", "slowB"] {
        assert!(
            front.contains(&format!("SpaLib_.rpc {ctor}ReqCodec")),
            "`{ctor}` must be an async RPC (Spa.rpc):\n{front}"
        );
    }
    for ctor in ["slow", "call", "slowA", "slowB"] {
        assert!(
            !front.contains(&format!("SpaLib_.rpcHold {ctor}ReqCodec")),
            "`{ctor}` needs no server data for its own write — it may not hold:\n{front}"
        );
    }
    // The basket steps write a server price: they hold. `Tracked` is both a
    // follow-up of `AddToBasket` and reached inside the `SignIn` chain, which
    // reads `tracks` on the server. `Tracked` computes `tracks + 1`, so since
    // v0.33.0 it is promoted (§30): it runs on the server in both chains and
    // never crosses the wire, under an empty tag or any other.
    assert!(
        front.contains("SpaLib_.rpcHold addToBasketReqCodec")
            && front.contains("SpaLib_.rpcHold signInReqCodec")
            && !front.contains("\"Tracked\" ->"),
        "the basket steps hold and `Tracked` runs on the server:\n{front}"
    );
    assert!(
        !back.contains("[ \"\", \"\" ]"),
        "no empty follow-up tag:\n{back}"
    );
    for (root, result) in [
        ("Call", "Answered"),
        ("Slow", "SlowDone"),
        ("SlowA", "GotA"),
        ("SlowB", "GotB"),
    ] {
        assert!(
            front.contains(&format!("update ({result} spaResult_) model")),
            "`{root}`'s result must be dispatched as `{result}` in the client:\n{front}"
        );
        assert!(
            front.contains(&format!("        {result} ")),
            "`{result}` must stay a client arm:\n{front}"
        );
    }
    assert!(
        front.contains("Noise.encrypt") && !back.contains("POST /_rpc/Seal"),
        "`Seal` is a client arm (the device holds the transport)"
    );
    for ctor in ["call", "slow", "slowA", "slowB"] {
        let handler = back
            .split(&format!("{ctor}Handler req ="))
            .nth(1)
            .and_then(|r| r.split("\n\n\n").next())
            .unwrap_or_default();
        assert!(
            !handler.contains("spaChainSettle_"),
            "`{ctor}`'s client continuation may not settle on the server:\n{handler}"
        );
    }
}

/// An arm whose own model write needs server data (an inline `Task.run`) is a
/// HOLD RPC: later Msgs wait for its answer, as they wait on a Sky.Live session
/// during a synchronous update, so `Inc` twice counts to 2 and a draft typed
/// during `Save` is applied after it.
#[test]
fn rpc_consistency_fixture_holds_arms_whose_write_needs_server_data() {
    let (front, _) = split_named("spa-rpc-consistency");
    for ctor in ["inc", "save", "setName", "hit", "touch"] {
        assert!(
            front.contains(&format!("SpaLib_.rpcHold {ctor}ReqCodec")),
            "`{ctor}` writes a server value into the model: it must hold (Spa.rpcHold):\n{front}"
        );
    }
}

/// `Sky.Core.WebSocket` is a client effect: an arm that connects, sends or
/// receives runs in the wasm client (over the browser WebSocket API), never
/// behind an RPC, and the backend serves the socket through `App.api`.
#[test]
fn websocket_calls_stay_in_the_client() {
    let (front, back) = split_named("spa-websocket");
    assert!(
        front.contains("WebSocket.connect \"/ws\"")
            && front.contains("WebSocket.onMessage s Got")
            && front.contains("WebSocket.receiveWithin 5000 s"),
        "the socket calls must stay in the client:\n{front}"
    );
    assert!(
        !back.contains("POST /_rpc/"),
        "no WebSocket arm may become an RPC:\n{back}"
    );
}

/// The WebSocket fixture builds for `--target web:app`: the wasm client links
/// the browser WebSocket kernels (runtime-go websocket_wasm.go) and the model's
/// `Maybe WebSocket` field. Go-gated.
#[test]
fn websocket_fixture_builds_both_trees() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-websocket"),
        &proj,
    );
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let split = proj.join(".skyapp/web-app/.split");
    let ok = out.status.success()
        && split.join("backend/sky-out/app").is_file()
        && dist_has_wasm(&split.join("frontend/dist"));
    let back = std::fs::read_to_string(split.join("backend/src/Main.sky")).unwrap_or_default();
    let front = std::fs::read_to_string(split.join("frontend/src/Main.sky")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        ok,
        "the web:app build must produce the backend and the wasm client:\n{log}"
    );
    // The client-held socket (`sock : Maybe WebSocket`) cannot be encoded
    // (the v0.27.0 Encodable rule): the saved model writes it `Nothing` and a
    // decoded model clears it, through `Spa_modelToJson` / `Spa_modelFromJson`.
    assert!(
        front.contains("spaModelToJson_ ({ m_ | sock = Nothing")
            && front.contains("m_ | sock = Nothing"),
        "the saved model must leave the client socket out:\n{front}"
    );
    // `withRoutes routes` names ONE table that mixes a page route with the
    // `App.api "GET /ws"` upgrade: the endpoint must be mounted on the backend
    // (it used to stay in the client route table, and `/ws` answered 404).
    assert!(
        back.contains("spaApiRoutes_") && back.contains("SpaApp_.apiServerRoute"),
        "the backend must mount the `App.api \"GET /ws\"` endpoint:\n{back}"
    );
}

/// A scratch copy of `fixtures/<name>` with `edits` applied (`(file, from, to)`,
/// each `from` occurring exactly once), built with `sky build --target web:app`.
fn web_app_build(
    name: &str,
    edits: &[(&str, &str, &str)],
) -> (PathBuf, std::process::Output, String) {
    web_app_build_entry(name, "src/Main.sky", edits)
}

/// [`web_app_build`] for the app entry `entry` (`src/Other.sky`).
fn web_app_build_entry(
    name: &str,
    entry: &str,
    edits: &[(&str, &str, &str)],
) -> (PathBuf, std::process::Output, String) {
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
        &proj,
    );
    for (file, from, to) in edits {
        let p = proj.join(file);
        let src = std::fs::read_to_string(&p).unwrap();
        assert_eq!(
            src.matches(from).count(),
            1,
            "`{from}` must occur once in {file}"
        );
        std::fs::write(&p, src.replacen(from, to, 1)).unwrap();
    }
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", entry])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (proj, out, log)
}

fn split_file(proj: &std::path::Path, rel: &str) -> String {
    std::fs::read_to_string(proj.join(".skyapp/web-app/.split").join(rel)).unwrap_or_default()
}

/// The `X-Sky-Wire` header a current (v0.27.0+) client sends, with the wire
/// hash the split recorded for `proj` (E-4). A request WITHOUT it is a legacy
/// page: its follow-up branch runs the follow-ups on the server and answers
/// none, so a test of the follow-up a current client runs must send it.
fn split_wire_header(proj: &std::path::Path) -> String {
    format!("X-Sky-Wire: {}", split_wire(proj))
}

/// The wire hash the split recorded for `proj` (the `X-Sky-Wire` value).
fn split_wire(proj: &std::path::Path) -> String {
    split_dir_wire(&proj.join(".skyapp/web-app/.split"))
}

/// The wire hash of the split in `split_dir` (`sky spa-split --out <dir>`).
fn split_dir_wire(split_dir: &std::path::Path) -> String {
    let toml = std::fs::read_to_string(split_dir.join("frontend/sky.toml")).unwrap_or_default();
    toml.lines()
        .find_map(|l| l.trim().strip_prefix("wire = \""))
        .map(|w| w.trim_end_matches('"').to_string())
        .unwrap_or_else(|| panic!("the frontend records its wire hash:\n{toml}"))
}

/// A page of `proj`'s running backend, opened as the browser opens it.
#[cfg(unix)]
fn open_tab(proj: &std::path::Path, port: u16, path: &str) -> SpaTab {
    let (tab, a) = SpaTab::open(port, path, &split_wire(proj));
    assert!(
        a.status == 200 || a.status == 404,
        "the page {path} must load: {a:?}"
    );
    tab
}

/// Start the split backend of `proj` on a free port.
#[cfg(unix)]
fn start_split_backend(proj: &std::path::Path) -> (ChildGroup, u16) {
    let port = free_port();
    let dir = proj.join(".skyapp/web-app/.split/backend");
    let log = dir.join("server.log");
    let child = ChildGroup::spawn(
        Command::new(dir.join("sky-out/app"))
            .current_dir(&dir)
            .env("PORT", port.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(std::fs::File::create(dir.join("server.err")).unwrap()),
    )
    .expect("start the split backend");
    assert!(
        wait_for_spa_backend(&log, 120),
        "the split backend did not start:\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    (child, port)
}

/// Build `proj` as a Sky.Live app and start it on a free port.
#[cfg(unix)]
fn start_live_app(proj: &std::path::Path) -> (ChildGroup, u16) {
    let live = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(proj)
        .output()
        .expect("run sky build (Sky.Live)");
    assert!(
        live.status.success(),
        "the Sky.Live build failed:\n{}{}",
        String::from_utf8_lossy(&live.stdout),
        String::from_utf8_lossy(&live.stderr)
    );
    let port = free_port();
    let log = proj.join("live.log");
    let child = ChildGroup::spawn(
        Command::new(proj.join("sky-out/app"))
            .current_dir(proj)
            .env("SKY_LIVE_PORT", port.to_string())
            .env("PORT", port.to_string())
            .env_remove("SKY_LIVE_STORE")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(std::fs::File::create(proj.join("live.err")).unwrap()),
    )
    .expect("start the Sky.Live app");
    assert!(
        wait_for_log(&log, &format!("listening on :{port}"), 120),
        "the Sky.Live app did not start:\n{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    (child, port)
}

/// The first `ARM …` line written to `log` after byte `from`. When a line is
/// expected, the log is polled for up to 15 s: a slow runner writes it late,
/// and a fixed sleep then read turned that into a false red (G-3). When none is
/// expected, the log is read after a settle time, as before: absence cannot be
/// polled for.
fn arm_line_after(log: &std::path::Path, from: usize, expect: bool) -> String {
    let read = || {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .get(from..)
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.find("ARM ").map(|i| l[i..].trim().to_string()))
    };
    if expect {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if let Some(line) = read() {
                return line;
            }
            if std::time::Instant::now() >= deadline {
                return String::new();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    read().unwrap_or_default()
}

/// Press the `i`-th button of the Live app and return the text that follows
/// `prefix` in the re-rendered page, up to the next `<`.
fn live_press_and_read(port: u16, jar: &std::path::Path, i: usize, prefix: &str) -> String {
    let page = curl_get_jar(port, "/", jar);
    let hids = handler_ids(&page);
    let hid = hids
        .get(i)
        .unwrap_or_else(|| panic!("no button {i} in the Live page:\n{page}"));
    assert_eq!(live_event(port, jar, hid), "200", "Live event {i}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let body = curl_get_jar(port, "/", jar);
    let rest = &body[body
        .find(prefix)
        .unwrap_or_else(|| panic!("`{prefix}` not rendered:\n{body}"))
        + prefix.len()..];
    rest[..rest.find('<').unwrap_or(rest.len())].to_string()
}

/// The value the client's `Got` arm writes to `out` after a `Fetch` RPC, for
/// the fixtures whose `Got` is a client arm. Since v0.27.0 such a continuation
/// is never settled on the server (docs/skyspa/auto-split.md §18, "only server
/// continuations chain"): the RPC answers the task's `result`, the client
/// dispatches `Got result` through its own `update`. Both fixtures' `Got` arms
/// write `"failed"` for an `Err`; an `Ok` is not expected (port 1 refuses).
fn client_got_out(front: &str, posted: &(u32, String)) -> String {
    assert!(
        front.contains("update (Got spaResult_)"),
        "the client dispatches the RPC's result to its own `Got` arm:\n{front}"
    );
    let v: serde_json::Value = serde_json::from_str(&posted.1).unwrap();
    match v["result"][0][0].as_str() {
        Some("Err") => "failed".to_string(),
        other => panic!("the RPC must answer the task's Err result, got {other:?}: {posted:?}"),
    }
}

/// With `App.withClientCrypto`, a client arm seals under a key it derived with
/// `Kdf` (the explicit-nonce AEAD) and computes a MAC: both run in the wasm
/// client. Before, the build refused the arm as "client-held crypto (Kdf) and
/// a server effect (… Crypto.chacha20Poly1305Seal)", and `Crypto.hmacSha256`
/// forced an RPC. Without the opt-in both stay server branches (the client
/// holds no keys by default).
#[test]
fn client_crypto_seals_and_macs_in_the_client_under_the_opt_in() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-client-crypto-aead", &[]);
    assert!(
        log.contains("server branches (→ RPC): (none)")
            && log.contains("client branches (local): Seal, Mac"),
        "Seal and Mac must be client branches under the opt-in:\n{log}"
    );
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("Crypto.chacha20Poly1305Seal") && front.contains("Crypto.hmacSha256"),
        "the client update keeps the AEAD and the MAC:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
        assert!(dist_has_wasm(
            &proj.join(".skyapp/web-app/.split/frontend/dist")
        ));
    }
    let _ = std::fs::remove_dir_all(&proj);

    let (proj, _, log) = web_app_build(
        "spa-client-crypto-aead",
        &[(
            "src/Main.sky",
            "\n            |> App.withClientCrypto)",
            // Without the opt-in.
            ")",
        )],
    );
    assert!(
        log.contains("server branches (→ RPC): Seal, Mac"),
        "without the opt-in the keyed crypto stays on the server:\n{log}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// Pure stdlib kernels with no pseudo-module (`Bytes.slice`, `Bytes.length`,
/// `Bytes.toHex`) and pure time formatting run in the client. Before, each
/// sent its branch to the server: `server branches (→ RPC): Slice, Length,
/// Hex`.
#[test]
fn pure_stdlib_kernels_stay_in_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-pure-kernels", &[]);
    assert!(
        log.contains("server branches (→ RPC): (none)")
            && log.contains("client branches (local): Slice, Length, Hex, Stamp, Plain"),
        "every branch is pure and must stay in the client:\n{log}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A comment with parentheses above a server arm does not change how the
/// split reads the arm. Before, the pattern's span started at the comment and
/// the split refused the arm ("could not read the argument types or the
/// pattern of this branch").
#[test]
fn a_comment_above_a_server_arm_does_not_change_the_split() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-arm-comment", &[]);
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("Fetch ((Ok url) as spaArg0_) ->"),
        "the server arm is read and rewritten positionally:\n{log}\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A server-only `Net.send` excludes only itself: the entry's own pure `send`
/// stays in the client. Before, exclusion was by bare name, so both were
/// dropped and the client failed with `Undefined name: send`. The server arm
/// answers as the Live app does.
#[test]
#[cfg(unix)]
fn a_server_only_function_excludes_only_itself_not_a_same_named_client_function() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-tainted-name-scope", &[]);
    assert!(
        log.lines()
            .any(|l| l.contains("excluded from frontend (server-tainted):")
                && l.split([':', ',']).any(|n| n.trim() == "Net.send")),
        "the excluded binding is named with its module:\n{log}"
    );
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("\nsend model =") && front.contains("( send model, Cmd.none )"),
        "the entry's own `send` stays in the client:\n{front}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (back, back_port) = start_split_backend(&proj);
    let posted = curl_post_status_body(
        back_port,
        "/_rpc/Fetch",
        r#"{"spaArg0_":["Ok","http://127.0.0.1:1/"]}"#,
    )
    .expect("POST /_rpc/Fetch");
    assert_eq!(posted.0, 200, "{posted:?}");
    drop(back);
    let client_out = client_got_out(&front, &posted);
    let (live, live_port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let live_out = live_press_and_read(live_port, &jar, 0, "OUT=");
    drop(live);
    assert_eq!(
        format!("{client_out} COUNT=0"),
        live_out,
        "the split must end where the Live app renders"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A module whose only function runs on the server keeps its TYPES in the
/// client. Before, the whole module was left out of the client and the client
/// `Msg` lost `Shape.Batch` (`Undefined name: Shape.Batch`). The client-result
/// RPC answers the batch the Live app renders.
#[test]
#[cfg(unix)]
fn a_server_only_module_keeps_its_types_in_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-server-module-types", &[]);
    let shape = split_file(&proj, "frontend/src/Shape.sky");
    assert!(
        shape.contains("module Shape exposing (Batch") && !shape.contains("fetch n ="),
        "the client keeps `Shape`'s type and drops its server function:\n{log}\n{shape}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (back, back_port) = start_split_backend(&proj);
    let posted = curl_post_status_body(back_port, "/_rpc/Ask", r#"{"spaArg0_":["Ok",1]}"#)
        .expect("POST /_rpc/Ask");
    drop(back);
    assert_eq!(posted.0, 200, "{posted:?}");
    assert!(
        posted.1.contains("\"next\":2") && posted.1.contains("\"ready\":false"),
        "the RPC answers the batch `Shape.fetch 1` returns: {posted:?}"
    );
    let (live, live_port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let live_out = live_press_and_read(live_port, &jar, 0, "NEXT=");
    drop(live);
    assert_eq!(
        live_out, "2 not ready",
        "the Live app renders the same batch"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A wire record copied into `Shared` that names another module's type gets
/// what that type needs. Before, the copy lost it (`Undefined name:
/// Chan.Batch`; in this fixture a type mismatch). The client-result RPC
/// answers the nested record.
///
/// Since v0.30.0 `Shared` names every type of another module through a
/// generated alias and imports that module once under it (`import Shape as
/// SpaTy_Shape_`, `at : SpaTy_Shape_.Point`), whatever alias the source wrote
/// and whether or not the module has a server function. Before, it imported a
/// pure module `exposing (..)` under the source's alias (two modules that
/// export one name then made a bare use ambiguous, `[E1012]`) and copied the
/// type of a server module (its client copy then lost the type, `[E2001]`).
#[test]
#[cfg(unix)]
fn a_copied_wire_record_brings_the_types_it_names() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let go = required(Need::Go, have_go());
    let (proj, out, log) = web_app_build("spa-shared-foreign-type", &[]);
    let shared = split_file(&proj, "shared/Shared.sky");
    assert!(
        shared.contains("import Shape as SpaTy_Shape_")
            && shared.contains("at : SpaTy_Shape_.Point")
            && !shared.contains("import Shape exposing"),
        "Shared imports the pure module the copied record names, qualified:\n{shared}"
    );
    if go {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
        let (back, back_port) = start_split_backend(&proj);
        let url = format!("http://127.0.0.1:{back_port}/");
        let posted = curl_post_status_body(
            back_port,
            "/_rpc/Fetch",
            &format!(r#"{{"spaArg0_":["Ok","{url}"]}}"#),
        )
        .expect("POST /_rpc/Fetch");
        drop(back);
        assert_eq!(posted.0, 200, "{posted:?}");
        assert!(
            posted.1.contains("\"at\"") && posted.1.contains("\"y\":0") && posted.1.contains(&url),
            "the answer carries the nested `Shape.Point`: {posted:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);

    // The same record under an import alias.
    let (proj, out, log) = web_app_build(
        "spa-shared-foreign-type",
        &[
            ("src/Main.sky", "import Shape\n", "import Shape as S\n"),
            (
                "src/Main.sky",
                "    , at : Shape.Point\n",
                "    , at : S.Point\n",
            ),
            ("src/Main.sky", "(.x Shape.origin)", "(.x S.origin)"),
        ],
    );
    let shared = split_file(&proj, "shared/Shared.sky");
    assert!(
        shared.contains("import Shape as SpaTy_Shape_")
            && shared.contains("at : SpaTy_Shape_.Point")
            && !shared.contains("import Shape as S "),
        "Shared names the type through its generated alias, not the source's:\n{shared}"
    );
    if go {
        assert!(
            out.status.success(),
            "the aliased web:app build failed:\n{log}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);

    // The named type lives in a module with a server function: `Shared`
    // imports that module too (its client copy keeps the type).
    let (proj, out, log) = web_app_build(
        "spa-shared-foreign-type",
        &[
            (
                "src/Shape.sky",
                "module Shape exposing (Point, origin)\n\nimport Sky.Core.Prelude exposing (..)\n",
                "module Shape exposing (Point, origin, ping)\n\nimport Sky.Core.Http as Http\nimport Sky.Core.Prelude exposing (..)\n\n\nping : String -> Task Error Int\nping url =\n    Http.get url |> Task.map .status\n",
            ),
        ],
    );
    let shared = split_file(&proj, "shared/Shared.sky");
    assert!(
        !shared.contains("type alias Point")
            && shared.contains("at : SpaTy_Shape_.Point")
            && shared.contains("import Shape as SpaTy_Shape_"),
        "a server module's type is named in place, not copied into Shared:\n{shared}"
    );
    if go {
        assert!(
            out.status.success(),
            "the web:app build with a server module failed:\n{log}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// Build `fixture` as web:app (with `edits`), write `data` files into the
/// split backend's working directory, start the backend and POST `body` to
/// `/_rpc/<msg>`. Returns the Shared source and the answer. Without Go only
/// the generated sources are returned (answer `None`).
#[cfg(unix)]
fn split_and_post(
    fixture: &str,
    edits: &[(&str, &str, &str)],
    data: &[(&str, &str)],
    msg: &str,
    body: &str,
) -> (PathBuf, String, Option<(u32, String)>) {
    let (proj, out, log) = web_app_build(fixture, edits);
    let shared = split_file(&proj, "shared/Shared.sky");
    if !required(Need::Go, have_go()) {
        return (proj, shared, None);
    }
    assert!(
        out.status.success(),
        "the web:app build of `{fixture}` failed:\n{log}\n--- Shared.sky ---\n{shared}"
    );
    let dir = proj.join(".skyapp/web-app/.split/backend");
    for (name, text) in data {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let (back, port) = start_split_backend(&proj);
    let posted = curl_post_status_body(port, &format!("/_rpc/{msg}"), body);
    drop(back);
    (proj, shared, posted)
}

/// D2: a record alias that names another module's record alias
/// (`View.CardView = Store.CardView`, both modules with a server function)
/// crosses the wire. Before, `Shared` copied `Store`'s record and `Store`'s
/// client copy dropped its own declaration and imported it from `Shared`,
/// which `exposing (..)` does not re-export, so `View.CardView` named a
/// missing type (`[E2001] type mismatch: record vs CardView`). Now `Shared`
/// copies no type of another module: it imports `Store` under a generated
/// alias and names `SpaTy_Store_.CardView`, and every client copy keeps its
/// own declarations.
#[test]
#[cfg(unix)]
fn a_record_alias_chain_through_server_modules_crosses_the_split() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, shared, posted) = split_and_post(
        "spa-alias-chain",
        &[],
        &[("card.txt", "from-disk")],
        "Load",
        "{}",
    );
    assert!(
        shared.contains("import Store as SpaTy_Store_")
            && shared.contains("SpaTy_Store_.CardView")
            && !shared.contains("type alias CardView"),
        "Shared imports the declaring module qualified and copies no type:\n{shared}"
    );
    let store = split_file(&proj, "frontend/src/Store.sky");
    assert!(
        store.contains("type alias CardView") && !store.contains("import Shared"),
        "the client copy of `Store` keeps its own record and needs no Shared:\n{store}"
    );
    if let Some(posted) = posted {
        assert_eq!(posted.0, 200, "{posted:?}");
        assert!(
            posted.1.contains("\"title\":\"from-disk\""),
            "the server arm answers the record it read: {posted:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// D2 through the `Msg` module: a pure module holds `Model` and `Msg` and
/// aliases a record of a module with a server function, which also declares
/// the record's codec. Before, `Shared` copied the record and the codec and
/// the server module's client copy lost them (`[E2001] type mismatch:
/// CardView vs record`). Now `Shared` imports that module qualified and uses
/// its codec in place.
#[test]
#[cfg(unix)]
fn a_record_alias_chain_through_the_msg_module_crosses_the_split() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, shared, posted) = split_and_post(
        "spa-alias-chain-msg",
        &[],
        &[("card.txt", "from-disk")],
        "Load",
        "{}",
    );
    assert!(
        shared.contains("import Cards as SpaTy_Cards_")
            && shared.contains("SpaTy_Cards_.cardViewCodec")
            && !shared.contains("cardViewCodec =")
            && !shared.contains("type alias CardView =\n    { title"),
        "Shared uses the server module's codec in place, qualified:\n{shared}"
    );
    let cards = split_file(&proj, "frontend/src/Cards.sky");
    assert!(
        cards.contains("type alias CardView")
            && cards.contains("cardViewCodec =")
            && !cards.contains("loadCard _ ="),
        "the client copy of `Cards` keeps its record and pure codec, not its server function:\n{cards}"
    );
    if let Some(posted) = posted {
        assert_eq!(posted.0, 200, "{posted:?}");
        assert!(posted.1.contains("\"title\":\"from-disk\""), "{posted:?}");
    }
    let _ = std::fs::remove_dir_all(&proj);

    // The same program without a user codec: the record is auto-derived.
    let (proj, shared, posted) = split_and_post(
        "spa-alias-chain-msg",
        &[(
            "src/Cards.sky",
            "\n\ncardViewCodec : Codec CardView\ncardViewCodec =\n    Codec.object CardView |> Codec.field \"title\" .title Codec.string\n        |> Codec.buildObject\n",
            "\n",
        )],
        &[("card.txt", "from-disk")],
        "Load",
        "{}",
    );
    assert!(
        shared.contains("SpaTy_Cards_.CardView")
            && !shared.contains("type alias CardView =\n    { title"),
        "the auto-derived codec names the record qualified:\n{shared}"
    );
    if let Some(posted) = posted {
        assert_eq!(posted.0, 200, "{posted:?}");
        assert!(posted.1.contains("\"title\":\"from-disk\""), "{posted:?}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// D3: two pure modules export a constructor of the same name (`P1.Matched`,
/// `P2.Matched`) and a record of the same name (`P1.Refusal`,
/// `P2.Refusal`). Before, `Shared` imported both `exposing (..)` and the
/// generated blanks wrote `Matched` bare (`[E1012]`), and the split refused
/// the two `Refusal` records. Now every generated reference is qualified
/// (`SpaTy_P1_.Matched`) and each record gets its own codec.
#[test]
#[cfg(unix)]
fn generated_shared_code_names_user_types_and_constructors_qualified() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, shared, posted) = split_and_post(
        "spa-shared-ctor-clash",
        &[],
        &[("x.txt", "from-disk")],
        "Load",
        "{}",
    );
    assert!(
        !shared.contains("import P1 exposing") && !shared.contains("import P2 exposing"),
        "Shared imports no project module exposing everything:\n{shared}"
    );
    assert!(
        shared.contains("import P1 as SpaTy_P1_")
            && shared.contains("import P2 as SpaTy_P2_")
            && shared.contains("SpaTy_P1_.Matched")
            && shared.contains("SpaTy_P2_.Refusal")
            && shared.contains("SpaTy_P1_.Refusal"),
        "generated code names each project type and constructor by its module:\n{shared}"
    );
    if let Some(posted) = posted {
        assert_eq!(posted.0, 200, "{posted:?}");
        assert!(
            posted.1.contains("\"title\":\"from-disk\"")
                && posted.1.contains("\"code\":7")
                && posted.1.contains("\"why\":\"from-disk\""),
            "the answer carries both records: {posted:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// D4: a pure module (`Wire`) names a record of a module with a server
/// function (`Tags.Tag`), and the model holds both. Before, `Shared` copied
/// `Tag`, `Tags`' client copy imported it back from `Shared`, and `Shared`
/// imported `Wire`: the cycle `Wire -> Tags -> Shared -> Wire` (`[E1010]`).
/// The same holds through a chain of pure modules (`Wire -> Extra -> Inner
/// -> Tags`). Now `Shared` imports `Wire` and `Tags` qualified and no module
/// it imports imports `Shared`.
#[test]
#[cfg(unix)]
fn shared_imports_no_module_that_imports_shared() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    for fixture in ["spa-shared-cycle", "spa-shared-cycle-chain"] {
        let (proj, shared, posted) =
            split_and_post(fixture, &[], &[("tag.txt", "from-disk")], "Load", "{}");
        assert!(
            shared.contains("import Wire as SpaTy_Wire_")
                && shared.contains("import Tags as SpaTy_Tags_")
                && !shared.contains("type alias Tag"),
            "`{fixture}`: Shared imports the declaring modules and copies no type:\n{shared}"
        );
        for m in ["Tags", "Wire", "Extra", "Inner"] {
            let text = split_file(&proj, &format!("frontend/src/{m}.sky"));
            assert!(
                !text.contains("import Shared"),
                "`{fixture}`: the client copy of `{m}` must not import Shared:\n{text}"
            );
        }
        if let Some(posted) = posted {
            assert_eq!(posted.0, 200, "`{fixture}`: {posted:?}");
            assert!(
                posted.1.contains("\"label\":\"from-disk\""),
                "`{fixture}`: {posted:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&proj);
    }
}

/// D1 with D2-D4 (v0.30.0): the app is a second entry `src/Other.sky`
/// (`module Other`) beside a project `src/Main.sky` program, and its wire
/// types live in sibling modules: `P1` and `P2` both export a constructor
/// `Matched`, and `View.CardView` aliases `Store.CardView` (both modules
/// with a server function). The generated entry keeps `module Other`,
/// `Shared` names every project type and constructor through its module's
/// `SpaTy_` alias (never through the entry or the project `Main`), both legs
/// build, and the backend answers the server arm.
#[test]
#[cfg(unix)]
fn a_second_entry_with_sibling_wire_types_splits_and_answers() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build_entry("spa-second-entry-wire", "src/Other.sky", &[]);
    let shared = split_file(&proj, "shared/Shared.sky");
    for half in ["backend", "frontend"] {
        let toml = split_file(&proj, &format!("{half}/sky.toml"));
        assert!(
            toml.contains("entry = \"src/Other.sky\""),
            "{half} is built from the named entry:\n{toml}\n{log}"
        );
        let entry = split_file(&proj, &format!("{half}/src/Other.sky"));
        assert!(
            entry.starts_with("module Other exposing"),
            "{half}:\n{entry}\n{log}"
        );
        let main = split_file(&proj, &format!("{half}/src/Main.sky"));
        assert!(
            main.is_empty() || main.contains("I AM THE PROJECT MAIN"),
            "{half}/src/Main.sky may only be the project's own Main:\n{main}"
        );
    }
    assert!(
        shared.contains("import P1 as SpaTy_P1_")
            && shared.contains("import P2 as SpaTy_P2_")
            && shared.contains("SpaTy_P1_.Matched")
            && shared.contains("SpaTy_P2_.Matched")
            && shared.contains("import Store as SpaTy_Store_")
            && shared.contains("SpaTy_Store_.CardView")
            && !shared.contains("import Main")
            && !shared.contains("import Other")
            && !shared.contains("SpaTy_Main_")
            && !shared.contains("SpaTy_Other_"),
        "Shared names sibling types by their module, never the entry or Main:\n{shared}\n{log}"
    );
    let store = split_file(&proj, "frontend/src/Store.sky");
    assert!(
        store.contains("type alias CardView") && !store.contains("import Shared"),
        "the client copy of `Store` keeps its own record:\n{store}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        out.status.success(),
        "the second entry with sibling wire types must build:\n{log}\n--- Shared.sky ---\n{shared}"
    );
    let dir = proj.join(".skyapp/web-app/.split/backend");
    std::fs::write(dir.join("x.txt"), "from-disk").unwrap();
    std::fs::write(dir.join("card.txt"), "view-disk").unwrap();
    let (back, port) = start_split_backend(&proj);
    let posted = curl_post_status_body(port, "/_rpc/Load", "{}");
    drop(back);
    let server_log = std::fs::read_to_string(dir.join("server.log")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        !server_log.contains("I AM THE PROJECT MAIN"),
        "the backend must not be the project's Main program:\n{server_log}"
    );
    let posted = posted.expect("POST /_rpc/Load must answer");
    assert_eq!(posted.0, 200, "{posted:?}");
    assert!(
        posted.1.contains("\"title\":\"from-disk\"")
            && posted.1.contains("\"label\":\"view-disk\"")
            && posted.1.contains("\"n\":7"),
        "the server arm answers every wire record: {posted:?}"
    );
}

/// A user codec the entry declares (`badgeCodec`, copied into `Shared`)
/// names values of another module bare, through `import Codecs exposing
/// (..)`: a codec (`labelCodec`) and a function (`trimmed`, through the
/// entry helper `trimmedLength` the codec also copies), and constructors of
/// `Codecs.Status` in a `case` pattern and an expression (`statusText`,
/// `statusOf`). `Shared` imports
/// `Codecs` only under its `SpaTy_` alias, so each bare reference must be
/// rewritten to `SpaTy_Codecs_.<name>`; both legs build and the server arm
/// answers through the user codec.
#[test]
#[cfg(unix)]
fn a_copied_entry_codec_naming_an_exposed_value_bare_is_qualified() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, shared, posted) = split_and_post(
        "spa-entry-codec-exposing",
        &[],
        &[("x.txt", "  from-disk  ")],
        "Load",
        "{}",
    );
    assert!(
        shared.contains("badgeCodec")
            && shared.contains("SpaTy_Codecs_.labelCodec")
            && shared.contains("SpaTy_Codecs_.trimmed")
            && shared.contains("SpaTy_Codecs_.Matched ->")
            && shared.contains("SpaTy_Codecs_.Open\n")
            && shared.contains("import Codecs as SpaTy_Codecs_")
            && !shared.contains("import Codecs exposing"),
        "the copied codec names `Codecs`' values through its alias:\n{shared}"
    );
    if let Some(posted) = posted {
        assert_eq!(posted.0, 200, "{posted:?}");
        assert!(
            posted.1.contains("from-disk") && posted.1.contains("\"status\":\"matched\""),
            "the answer goes through the user codec: {posted:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A result Msg that the server arm applies to a captured argument
/// (`Cmd.perform (Http.get url) (Got url)`) crosses whole: the RPC answers
/// the follow-up `Got url result`, which the client dispatches. Before, the
/// split made a client-result RPC and the client called `update (Got
/// resp.result)`, without `url`, which did not type-check.
#[test]
#[cfg(unix)]
fn a_result_msg_with_a_captured_argument_crosses_with_the_argument() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-captured-result-msg", &[]);
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        !front.contains("update (Got resp.result)") && !front.contains("update (Got spaResult_)"),
        "the client must not rebuild `Got` from the result alone:\n{front}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (back, back_port) = start_split_backend(&proj);
    let url = "http://127.0.0.1:1/";
    // A current client (E-4 wire header): the follow-up comes back for it.
    let wire = split_wire_header(&proj);
    let (code, _, body) = curl_post_with_headers(
        back_port,
        "/_rpc/Fetch",
        &format!(r#"{{"spaArg0_":["Ok","{url}"]}}"#),
        &[&wire],
    );
    let posted = (code, body);
    drop(back);
    assert_eq!(posted.0, 200, "{posted:?}");
    let v: serde_json::Value = serde_json::from_str(&posted.1).unwrap();
    let follow = v["spaFollow_"].as_str().unwrap_or_default().to_string();
    assert!(
        follow.contains("Got") && follow.contains(url) && follow.contains("Err"),
        "the follow-up carries `Got` with its captured url and the result: {posted:?}"
    );
    let (live, live_port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let live_out = live_press_and_read(live_port, &jar, 0, "OUT=");
    drop(live);
    assert_eq!(
        live_out,
        format!("{url} failed"),
        "the Live app runs `Got url (Err _)`"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// `init` and `update` given to `App.app` in any form: an inline lambda, a
/// function under another name, a `let`-bound lambda, an eta-expanded
/// `update`. Before, an inline `init` with a server branch gave a backend
/// that called an undefined `init`. The inline form is also run: its server
/// arm answers as the Live app does.
#[test]
#[cfg(unix)]
fn app_fields_in_any_form_build_with_a_server_branch() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let go = required(Need::Go, have_go());
    let (proj, out, log) = web_app_build("spa-inline-init", &[]);
    assert!(log.contains("server branches (→ RPC): Fetch"), "{log}");
    if go {
        assert!(
            out.status.success(),
            "the inline-init web:app build failed:\n{log}"
        );
        let (back, back_port) = start_split_backend(&proj);
        let posted = curl_post_status_body(
            back_port,
            "/_rpc/Fetch",
            r#"{"spaArg0_":["Ok","http://127.0.0.1:1/"]}"#,
        )
        .expect("POST /_rpc/Fetch");
        drop(back);
        assert_eq!(posted.0, 200, "{posted:?}");
        let front = split_file(&proj, "frontend/src/Main.sky");
        let client_out = client_got_out(&front, &posted);
        let (live, live_port) = start_live_app(&proj);
        let jar = proj.join("jar.txt");
        let live_out = live_press_and_read(live_port, &jar, 0, "OUT=");
        drop(live);
        assert_eq!(client_out, live_out, "{posted:?}");
    }
    let _ = std::fs::remove_dir_all(&proj);

    let variants: [(&str, &[(&str, &str, &str)]); 3] = [
        (
            "a named init and a renamed update",
            &[
                (
                    "src/Main.sky",
                    "            { init = \\_ -> ( { out = \"\" }, Cmd.none )\n            , update = update\n",
                    "            { init = start\n            , update = step\n",
                ),
                ("src/Main.sky", "update : Msg -> Model", "step : Msg -> Model"),
                ("src/Main.sky", "update msg model =", "step msg model ="),
                ("src/Main.sky", "\nmain =\n", "\nstart : () -> ( Model, Cmd Msg )\nstart _ =\n    ( { out = \"\" }, Cmd.none )\n\n\nmain =\n"),
            ],
        ),
        (
            "a let-bound init",
            &[
                (
                    "src/Main.sky",
                    "main =\n    App.run\n",
                    "main =\n    let\n        start =\n            \\_ -> ( { out = \"\" }, Cmd.none )\n    in\n    App.run\n",
                ),
                (
                    "src/Main.sky",
                    "            { init = \\_ -> ( { out = \"\" }, Cmd.none )\n",
                    "            { init = start\n",
                ),
            ],
        ),
        (
            "an eta-expanded update",
            &[(
                "src/Main.sky",
                "            , update = update\n",
                "            , update = \\msg model -> update msg model\n",
            )],
        ),
    ];
    for (what, edits) in variants {
        let (proj, out, log) = web_app_build("spa-inline-init", edits);
        assert!(!log.contains("Undefined name: init"), "{what}:\n{log}");
        if go {
            assert!(
                out.status.success(),
                "{what}: the web:app build failed:\n{log}"
            );
        }
        let _ = std::fs::remove_dir_all(&proj);
    }
}

/// A model that is not a record (`String`) with a server branch: the model
/// rides the wire whole. Before, the generated RPC handler treated it as a
/// record (`[macHandler] type mismatch: String vs record`). The RPC answers
/// the MAC the Live app renders.
#[test]
#[cfg(unix)]
fn a_non_record_model_crosses_the_wire_whole() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-nonrecord-model", &[]);
    assert!(log.contains("server branches (→ RPC): Mac"), "{log}");
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (back, back_port) = start_split_backend(&proj);
    let posted = curl_post_status_body(back_port, "/_rpc/Mac", r#"{"spaModel_":""}"#)
        .expect("POST /_rpc/Mac");
    drop(back);
    assert_eq!(posted.0, 200, "{posted:?}");
    let rpc: serde_json::Value = serde_json::from_str(&posted.1).unwrap();
    let (live, live_port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let live_out = live_press_and_read(live_port, &jar, 0, "MAC=");
    drop(live);
    assert_eq!(
        rpc["spaModel_"].as_str(),
        Some(live_out.as_str()),
        "{posted:?}"
    );
    assert_eq!(live_out.len(), 64, "a hex HMAC-SHA256: {live_out}");
    let _ = std::fs::remove_dir_all(&proj);
}

/// An `init` whose seed is not `()` is reported once, at the `init` field of
/// `App.app`, for every target, and the user's own text is shown. Before,
/// `sky check` / `sky build` put the caret on a rewritten `App.runLive` line
/// in `main`, a `--target web:app` build compiled a backend and then failed
/// in the generated `spaModelBlank_`, and the terminal and client runners
/// accepted the program.
#[test]
fn a_wrong_init_seed_is_reported_at_init_for_every_target() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/std-app-init-seed-error"),
        &proj,
    );
    for args in [
        vec!["check", "src/Main.sky"],
        vec!["build", "src/Main.sky"],
        vec!["build", "--target", "web:app", "src/Main.sky"],
        vec!["check", "--target", "web:app", "src/Main.sky"],
        vec!["check", "--target", "terminal:tui", "src/Main.sky"],
        vec!["check", "--target", "mobile:android", "src/Main.sky"],
    ] {
        let out = Command::new(SKY)
            .args(&args)
            .current_dir(&proj)
            .output()
            .expect("run sky");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.status.success(), "{args:?} must fail:\n{log}");
        assert!(
            log.contains("src/Main.sky:23:22 [E2001]")
                && log.contains("in the `init` field of the record passed to `Std.App.app`"),
            "{args:?}: the error is at `init`:\n{log}"
        );
        assert_eq!(
            log.matches("[E2001]").count(),
            1,
            "{args:?}: one error:\n{log}"
        );
        for bad in [
            "runLive",
            "runSpa",
            "spaModelBlank_",
            "SYNTHESISED",
            "Compilation successful",
        ] {
            assert!(
                !log.contains(bad),
                "{args:?}: `{bad}` must not appear:\n{log}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// `App.withAdmission`: the policy reaches the server on both web targets.
/// On Sky.Live it is installed before the app starts; on the Sky.Spa split the
/// build carries it into the backend's boot task (never into the client). The
/// app's own hook, written in Sky, decides each `App.api` request with the
/// request and the load: `Throttle` is a 429, `Shed` a 503, both with
/// `Retry-After` in whole seconds, and the `Load` it reads names the route
/// class, the route, the in-flight count, the limit and the VERIFIED session:
/// a forged `sky_spa` cookie (or a made-up Sky.Live id) is `Nothing`, so a
/// client cannot dodge a per-session rule by editing its cookie
/// and a real session (the Sky.Live cookie a page load sets, the `sky_spa`
/// token a server sign-in sets) reaches the hook as `Just` its own id.
#[test]
fn an_admission_policy_gates_api_routes_on_live_and_on_the_split_backend() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("std-app-admission", &[]);
    let backend = split_file(&proj, "backend/src/Main.sky");
    assert!(
        backend.contains("App.applyAdmission admission"),
        "the backend installs the policy at boot:\n{log}\n{backend}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let probe_session = |port: u16, mode: &str, cookie: &str, expect: &str| -> (String, String) {
        let mut cmd = Command::new("curl");
        cmd.args(["-s", "--max-time", "30", "-o", "/dev/null", "-D", "-"])
            .args(["-H", &format!("X-Load-Test: {mode}")]);
        if !cookie.is_empty() {
            cmd.args(["-H", &format!("Cookie: {cookie}")]);
        }
        if !expect.is_empty() {
            cmd.args(["-H", &format!("X-Expect-Session: {expect}")]);
        }
        let out = cmd
            .arg(format!("http://127.0.0.1:{port}/api/ping"))
            .output()
            .expect("curl GET /api/ping");
        let head = String::from_utf8_lossy(&out.stdout).into_owned();
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();
        let retry = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("retry-after")
                    .then(|| v.trim().to_string())
            })
            .unwrap_or_default();
        (status, retry)
    };
    let probe_with = |port: u16, mode: &str, cookie: &str| probe_session(port, mode, cookie, "");
    let probe = |port: u16, mode: &str| probe_with(port, mode, "");
    // The positive case: a request that carries a real session reaches the
    // hook with `load.session = Just <that id>`. The hook admits it only when
    // the id equals `X-Expect-Session`, throttles another id (6 s) and
    // Nothing (4 s).
    let real_session = |port: u16, what: &str, cookie: &str, sid: &str| {
        assert!(!sid.is_empty(), "{what}: the client got no session id");
        assert_eq!(
            probe_session(port, "session-is", cookie, sid),
            ("200".into(), String::new()),
            "{what}: the hook sees the request's own session id"
        );
        assert_eq!(
            probe_session(port, "session-is", cookie, "someone-else"),
            ("429".into(), "6".into()),
            "{what}: the hook's session is the real id, not any value"
        );
        assert_eq!(
            probe_session(port, "session-is", "", sid),
            ("429".into(), "4".into()),
            "{what}: no cookie is no session"
        );
    };
    let check = |port: u16, what: &str| {
        assert_eq!(
            probe(port, "none"),
            ("200".into(), String::new()),
            "{what}: admit"
        );
        assert_eq!(
            probe(port, "throttle"),
            ("429".into(), "3".into()),
            "{what}: throttle"
        );
        assert_eq!(
            probe(port, "shed"),
            ("503".into(), "1".into()),
            "{what}: shed"
        );
        assert_eq!(
            probe(port, "load"),
            ("429".into(), "5".into()),
            "{what}: the load the hook reads"
        );
        assert_eq!(
            probe_with(
                port,
                "session",
                "sky_spa=eyJhbGciOiJIUzI1NiJ9.eyJzaWQiOiJmb3JnZWQifQ.Zm9yZ2Vk; sky_sid=0123456789abcdef0123456789abcdef"
            ),
            ("429".into(), "4".into()),
            "{what}: a forged session cookie is no session"
        );
    };
    let (live, port) = start_live_app(&proj);
    check(port, "Sky.Live");
    // Sky.Live: the page request opens the session and sets its cookie, as
    // the browser's first load does. Its value is the session id.
    let jar = proj.join("admission-jar.txt");
    let _ = curl_get_jar(port, "/", &jar);
    let (name, sid) = std::fs::read_to_string(&jar)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            (cols.len() >= 7 && cols[5].starts_with("sky_sid"))
                .then(|| (cols[5].to_string(), cols[6].to_string()))
        })
        .last()
        .unwrap_or_default();
    real_session(port, "Sky.Live", &format!("{name}={sid}"), &sid);
    drop(live);
    let (split, port) = start_split_backend(&proj);
    check(port, "split backend");
    // The split backend: SignIn is a server arm that writes the session, so
    // its answer sets the signed `sky_spa` cookie, as the wasm client's first
    // sign-in does. The id is the token's `sid` claim.
    let mut tab = open_tab(&proj, port, "/");
    let login = tab.rpc("SignIn", r#"{"session":null,"uid":"u1"}"#, &[]);
    let cookie = tab.cookie.clone();
    assert!(
        cookie.starts_with("sky_spa="),
        "SignIn set no sky_spa cookie: {login:?}"
    );
    let token = cookie.strip_prefix("sky_spa=").unwrap_or_default();
    let sid = jwt_claim(token, "sid");
    real_session(port, "split backend", &cookie, &sid);
    drop(split);
    let _ = std::fs::remove_dir_all(&proj);
}

/// The string claim `name` of a JWT's payload (no signature check: the test
/// reads the token the server just issued).
fn jwt_claim(token: &str, name: &str) -> String {
    let payload = token.split('.').nth(1).unwrap_or_default();
    let mut bits: u32 = 0;
    let mut n = 0;
    let mut bytes = Vec::new();
    for c in payload.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            bytes.push((bits >> n) as u8);
        }
    }
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| v.get(name).and_then(|s| s.as_str()).map(str::to_string))
        .unwrap_or_default()
}

/// `Sub.onBreakpoint`, `Sub.viewport` and `Sub.onQuery`: on Sky.Live the query of each page
/// request reaches `update` before the page renders (a reload with the same
/// query keeps it), and the width the browser reports (the `__skyViewport`
/// event the client sends when it crosses a breakpoint) reaches it as the
/// breakpoint the server computes; the page hands the client the widths. The
/// same source builds as a Sky.Spa client whose subscriptions keep both leaves
/// (the wasm client reads `innerWidth` and `location.search`), and checks for a
/// terminal target, where they are inert.
#[test]
fn the_viewport_breakpoint_and_query_reach_update_on_live_and_build_for_every_target() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("std-app-viewport", &[]);
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("Sub.onBreakpoint [ 600, 900 ] LayoutChanged")
            && front.contains("Sub.viewport WidthChanged")
            && front.contains("Sub.onQuery QueryChanged"),
        "the client keeps all three subscriptions:\n{log}\n{front}"
    );
    let tui = Command::new(SKY)
        .args(["check", "--target", "terminal:tui", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky check --target terminal:tui");
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    assert!(
        tui.status.success(),
        "the terminal check failed:\n{}{}",
        String::from_utf8_lossy(&tui.stdout),
        String::from_utf8_lossy(&tui.stderr)
    );
    let (live, port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let page = curl_get_jar(port, "/?page=7", &jar);
    assert!(
        page.contains("BP=-1 PAGE=7 QUERIES=1")
            && page.contains(r#""bp":[600,900]"#)
            && page.contains(r#""vp":true"#),
        "the first paint shows the query and carries the widths and the width flag:\n{page}"
    );
    let page = curl_get_jar(port, "/?page=7", &jar);
    assert!(
        page.contains("PAGE=7 QUERIES=1"),
        "an unchanged query is not delivered again:\n{page}"
    );
    let jar_text = std::fs::read_to_string(&jar).unwrap_or_default();
    let csrf = jar_text
        .lines()
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            (cols.len() >= 7 && cols[5] == "__sky_csrf").then(|| cols[6].to_string())
        })
        .last()
        .unwrap_or_default();
    let post = |width: u32| {
        let out = Command::new("curl")
            .args([
                "-s",
                "--max-time",
                "30",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "-H",
                "Content-Type: application/json",
                "-H",
                &format!("X-Sky-Csrf: {csrf}"),
                "-X",
                "POST",
                "-d",
                &format!(
                    r#"{{"sessionId":"","msg":"__skyViewport","args":[{width}],"handlerId":""}}"#
                ),
                "-b",
            ])
            .arg(&jar)
            .arg(format!("http://127.0.0.1:{port}/_sky/event"))
            .output()
            .expect("curl POST __skyViewport");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(post(700), "200");
    assert_eq!(
        post(700),
        "204",
        "a report with the same breakpoint and the same width is a no-op"
    );
    assert_eq!(
        post(899),
        "200",
        "a new width in the same breakpoint reaches update"
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    let page = curl_get_jar(port, "/?page=8", &jar);
    drop(live);
    assert!(
        page.contains("BP=600 PAGE=8 QUERIES=2") && page.contains("W=899"),
        "the breakpoint, the width and the changed query reach update:\n{page}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// An app with no routes and a NotFound page (`App.withNotFound ()`, no
/// `App.withRoutes`) keeps its own `page : String` model field on every web
/// target. Before v0.30.0 Sky.Live wrote the NotFound page (`()`) into that
/// field on every request and the view rendered `{}`: with no routes the
/// runtime owns no page type, so it now writes the field only for an app with
/// routes. An unknown path still answers 404, with the app's view. A
/// route-less `web:app` build has no server render: its backend serves the
/// client shell, for `/` and (F8, v0.30.0) with 404 for an unknown path, while
/// a missing dist asset stays a plain 404. The wasm client writes the page field only
/// for an app with routes (`spaApplyURL`; the server-render resolver is covered
/// by `TestSpaSsrResolveModel_RoutelessAppKeepsUserPageField`).
#[test]
#[cfg(unix)]
fn a_routeless_app_keeps_its_own_page_field_on_live_and_web_app() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("std-app-routeless-page", &[]);
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let want = "PAGE=user-page-value COUNT=0";
    let check = |port: u16, what: &str| {
        let jar = proj.join(format!("jar-{port}.txt"));
        for path in ["/", "/no/such/page"] {
            let page = curl_get_jar(port, path, &jar);
            assert!(
                page.contains(want) && !page.contains("PAGE={}"),
                "{what} GET {path}: the view must see the model's own page field:\n{page}"
            );
        }
    };
    let (live, port) = start_live_app(&proj);
    check(port, "Sky.Live");
    let status = curl_status_ctype(port, "/no/such/page").map(|(c, _)| c);
    drop(live);
    assert_eq!(
        status,
        Some(404),
        "Sky.Live: an unknown path is still a 404"
    );
    let (split, port) = start_split_backend(&proj);
    let page = curl_get_jar(port, "/", &proj.join("jar-split.txt"));
    // F8: an unknown path of a route-less app is the client shell with 404,
    // as Sky.Live answers it with the app's view and 404. A missing dist
    // asset stays a plain 404, never the shell's HTML.
    let unknown = curl_get_jar(port, "/zz", &proj.join("jar-split.txt"));
    let unknown_status = curl_status_ctype(port, "/zz");
    let deep_status = curl_status_ctype(port, "/no/such/page").map(|(c, _)| c);
    let wasm = curl_status_ctype(port, "/main.0123456789abcdef.wasm");
    let wasm_body = curl_get_jar(port, "/main.0123456789abcdef.wasm", &proj.join("jar-w.txt"));
    let boot = curl_status_ctype(port, "/spa-boot.0123456789abcdef.js");
    drop(split);
    assert!(
        page.contains("spa-boot.") && !page.contains("PAGE={}"),
        "web:app backend GET /: the client shell is served:\n{page}"
    );
    assert!(
        unknown.contains("spa-boot."),
        "web:app backend GET /zz: the client shell boots the app's view:\n{unknown}"
    );
    assert_eq!(
        unknown_status.as_ref().map(|(c, _)| *c),
        Some(404),
        "web:app backend GET /zz: an unknown path is a 404, as on Sky.Live"
    );
    assert!(
        unknown_status
            .as_ref()
            .is_some_and(|(_, t)| t.starts_with("text/html")),
        "web:app backend GET /zz: the shell is HTML: {unknown_status:?}"
    );
    assert_eq!(deep_status, Some(404), "web:app backend GET /no/such/page");
    assert_eq!(
        wasm.as_ref().map(|(c, _)| *c),
        Some(404),
        "a missing wasm stays a 404"
    );
    assert!(
        !wasm_body.contains("spa-boot.") && !wasm.is_some_and(|(_, t)| t.starts_with("text/html")),
        "a missing wasm is never the shell's HTML:\n{wasm_body}"
    );
    assert!(
        !boot
            .as_ref()
            .is_some_and(|(_, t)| t.starts_with("text/html")),
        "a missing boot loader is never HTML: {boot:?}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A routed app's page type is the type of the model's `page` field (D7
/// follow-up, v0.30.0). The runtime writes the routed page (and the NotFound
/// page) into `model.page` on every request, but `App.withRoutes` never tied
/// the App's `page` parameter to that field. A program whose routes give a
/// `String` page while the model holds `page : Route` passed `sky check`,
/// built, and then every request was a 500 (`reflect.Set: value of type string
/// is not assignable to type main.Main_Route`) on Sky.Live and on the
/// `web:app` backend. With a second enum of the same arity the wrong write
/// passed unseen until the view's `case` panicked. Both shapes are now a
/// compile error on every target; the correct program builds and serves.
#[test]
#[cfg(unix)]
fn a_routed_page_must_have_the_model_page_type_on_live_and_web_app() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = "App.route \"/\" Dashboard";
    let detail = "App.routeParam \"/item/:id\" Detail";
    let not_found = "App.withNotFound Missing";
    let main = "src/Main.sky";
    // The routes set by a helper that a user custom type holds: the type of
    // `router` shows no `App`, so only the check at the served app sees the
    // mismatch (v0.30.0).
    let routes_block = "App.withRoutes\n                   [ App.route \"/\" Dashboard\n                   , App.routeParam \"/item/:id\" Detail\n                   ]";
    let router_helper = "type Router f s p m msg k\n    = Router (App.App f s p m msg k -> App.App f s p m msg k)\n\n\n\
                         router : Router f s String m msg k\nrouter =\n    Router (\\a -> App.withRoutes [ App.route \"/\" \"home\" ] a)\n\n\n\
                         runRouter : Router f s p m msg k -> App.App f s p m msg k -> App.App f s p m msg k\n\
                         runRouter (Router f) a =\n    f a\n\n\nmain =\n    App.run";
    let mismatches: [(&str, [(&str, &str, &str); 3]); 3] = [
        (
            "String pages",
            [
                (main, home, "App.route \"/\" \"home\""),
                (
                    main,
                    detail,
                    "App.routeParam \"/item/:id\" (\\s -> \"item:\" ++ s)",
                ),
                (main, not_found, "App.withNotFound \"missing\""),
            ],
        ),
        (
            "an enum of the same arity",
            [
                (main, home, "App.route \"/\" Home"),
                (main, detail, "App.route \"/about\" About"),
                (main, not_found, "App.withNotFound Gone"),
            ],
        ),
        (
            "a helper in a custom type",
            [
                (main, "main =\n    App.run", router_helper),
                (main, routes_block, "runRouter router"),
                (main, not_found, "App.withNotFound \"missing\""),
            ],
        ),
    ];
    for (what, edits) in mismatches {
        let (proj, out, log) = web_app_build("std-app-routed-page-type", &edits);
        let refused = |out: &std::process::Output, log: &str, how: &str| {
            assert!(
                !out.status.success(),
                "{what}, {how}: a route page that is not the model's page type must not build:\n{log}"
            );
            assert!(
                log.contains("E2001") && log.contains("model's `page` field"),
                "{what}, {how}: the error names the model's page field:\n{log}"
            );
        };
        refused(&out, &log, "sky build --target web:app");
        for args in [["check", "src/Main.sky"], ["build", "src/Main.sky"]] {
            let out = Command::new(SKY)
                .args(args)
                .current_dir(&proj)
                .output()
                .expect("run sky");
            let log = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            refused(&out, &log, &format!("sky {}", args[0]));
        }
        let _ = std::fs::remove_dir_all(&proj);
    }
    let (proj, out, log) = web_app_build("std-app-routed-page-type", &[]);
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (live, port) = start_live_app(&proj);
    let jar = proj.join("jar-live.txt");
    let home = curl_get_jar(port, "/", &jar);
    let detail = curl_get_jar(port, "/item/42", &jar);
    let missing = curl_get_jar(port, "/no/such/page", &jar);
    let missing_status = curl_status_ctype(port, "/no/such/page").map(|(c, _)| c);
    drop(live);
    assert!(
        home.contains("PAGE=dashboard TITLE=t"),
        "Sky.Live GET /:\n{home}"
    );
    assert!(
        detail.contains("PAGE=detail 42 TITLE=t"),
        "Sky.Live GET /item/42:\n{detail}"
    );
    assert!(
        missing.contains("PAGE=missing TITLE=t"),
        "Sky.Live GET /no/such/page:\n{missing}"
    );
    assert_eq!(
        missing_status,
        Some(404),
        "Sky.Live: an unknown path is a 404"
    );
    let (split, port) = start_split_backend(&proj);
    let jar = proj.join("jar-split.txt");
    let pages: Vec<(&str, Option<u32>, String)> = ["/", "/item/42"]
        .into_iter()
        .map(|p| {
            let status = curl_status_ctype(port, p).map(|(c, _)| c);
            (p, status, curl_get_jar(port, p, &jar))
        })
        .collect();
    drop(split);
    for (path, status, page) in pages {
        assert_eq!(status, Some(200), "web:app backend GET {path}:\n{page}");
        assert!(
            page.contains("spa-boot."),
            "web:app backend GET {path}: the client shell is served:\n{page}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// `Sub.onFragment`: the Sky.Live app receives the fragment its browser
/// client reports (the `__skyFragment` event, the path the client JS takes at
/// load and on hashchange) and renders it; the same source builds as a
/// Sky.Spa client whose subscriptions keep the leaf (the wasm client reads
/// `location.hash`), and checks for a terminal target, where it is inert.
#[test]
#[cfg(unix)]
fn the_url_fragment_reaches_update_on_live_and_builds_for_every_target() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("std-app-fragment", &[]);
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("Sub.onFragment FragmentChanged"),
        "the client keeps the fragment subscription:\n{log}\n{front}"
    );
    let tui = Command::new(SKY)
        .args(["check", "--target", "terminal:tui", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky check --target terminal:tui");
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    assert!(
        tui.status.success(),
        "the terminal check failed:\n{}{}",
        String::from_utf8_lossy(&tui.stdout),
        String::from_utf8_lossy(&tui.stderr)
    );
    let (live, port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let page = curl_get_jar(port, "/", &jar);
    assert!(page.contains("FRAG=none"), "{page}");
    let jar_text = std::fs::read_to_string(&jar).unwrap_or_default();
    let csrf = jar_text
        .lines()
        .filter_map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            (cols.len() >= 7 && cols[5] == "__sky_csrf").then(|| cols[6].to_string())
        })
        .last()
        .unwrap_or_default();
    let posted = Command::new("curl")
        .args([
            "-s",
            "--max-time",
            "30",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("X-Sky-Csrf: {csrf}"),
            "-X",
            "POST",
            "-d",
            r#"{"sessionId":"","msg":"__skyFragment","args":["part-2"],"handlerId":""}"#,
            "-b",
        ])
        .arg(&jar)
        .arg(format!("http://127.0.0.1:{port}/_sky/event"))
        .output()
        .expect("curl POST __skyFragment");
    assert_eq!(String::from_utf8_lossy(&posted.stdout).trim(), "200");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let page = curl_get_jar(port, "/", &jar);
    drop(live);
    assert!(
        page.contains("FRAG=part-2"),
        "the fragment reaches update:\n{page}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A record alias from a `[dependencies]` PATH package is a record in the
/// `--target web:app` split, as `sky check` and the Sky.Live build say. The
/// split's analysis loaded `.skydeps/` but not path packages, so `import
/// Geo.Shape exposing (Point)` named a missing module and the build failed
/// with `[update] type mismatch: Point vs record`. The fixture uses `Point`
/// in the model, in a client Msg payload, in the result of a server arm and
/// in the view; the server arm's result crosses the wire through a codec
/// derived from the dependency's declaration (named by its module in
/// `Shared`), and the RPC answers what the Sky.Live app renders.
#[test]
#[cfg(unix)]
fn a_record_alias_from_a_path_dependency_crosses_the_split() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let root = scratch();
    let _ = std::fs::remove_dir_all(&root);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-path-dep-record"),
        &root,
    );
    let proj = root.join("app");
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !log.contains("type mismatch") && !log.contains("anonymous record"),
        "the split must type-check the dependency's record alias:\n{log}"
    );
    // `Move`, `Place` and `Landed` compute `at` or `log`, which `Jump` reads
    // on the server, so they are promoted (v0.33.0, auto-split §30): `Move`
    // and `Place` are RPCs, and `Landed` settles inside `Jump`'s request.
    assert!(
        log.contains("server branches (→ RPC): Move, Place, Jump")
            && log.contains("client branches (local): (none)")
            && log.contains("Msg(s) [Landed] are server-internal"),
        "{log}"
    );
    let shared = split_file(&proj, "shared/Shared.sky");
    assert!(
        shared.contains("import Geo.Shape as SpaTy_Geo_Shape_")
            && shared.contains("at : SpaTy_Geo_Shape_.Point")
            && shared.contains("SpaCodec_.auto blankGeo_Shape_Point_"),
        "Shared names the dependency's type by its module and derives its codec:\n{shared}"
    );
    for leg in ["frontend", "backend"] {
        let toml = split_file(&proj, &format!("{leg}/sky.toml"));
        assert!(
            toml.contains("\"geo\" = { path = \"/") && toml.contains("/lib\" }"),
            "the {leg} project carries the path dependency by an absolute path:\n{toml}"
        );
    }
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (back, back_port) = start_split_backend(&proj);
    // A current client (E-4 wire header): the follow-up comes back for it.
    let mut tab = open_tab(&proj, back_port, "/");
    let a = tab.rpc("Jump", r#"{"at":{"x":1,"y":2},"log":""}"#, &[]);
    let posted = (a.status, a.body);
    drop(back);
    assert_eq!(posted.0, 200, "{posted:?}");
    // `Jump` writes `log`, and `Landed` (promoted) runs in the same request:
    // the answer carries both writes, and `at`, a `Point`, crosses through
    // the codec derived from the dependency.
    let v: serde_json::Value = serde_json::from_str(&posted.1).unwrap();
    assert_eq!(v["log"], "JL", "{posted:?}");
    assert_eq!(
        v["at"],
        serde_json::json!({ "x": 11, "y": 2 }),
        "the answer carries `Shape.shift 10 model.at`: {posted:?}"
    );
    let (live, live_port) = start_live_app(&proj);
    let jar = proj.join("jar.txt");
    let live_out = live_press_and_read(live_port, &jar, 2, "AT=");
    drop(live);
    assert_eq!(
        live_out, "11,2 LOG=JL",
        "the Live app lands on the same point"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Every type the split generates a codec for is resolved by its MODULE,
/// never by its bare name, in both directions. The app declares `type alias
/// Pending`, and a Msg carries the stdlib's `Cpace.Pending` (device key
/// material under `App.withClientCrypto`). `Fetch`'s command cannot be read,
/// so the split writes a follow-up codec for every Msg it can. Before, it
/// resolved `Cpace.Pending` to the app's record: the build failed with
/// `[spaEncodeFollow_] type mismatch: Pending vs record`, and the "no key on
/// a wire" rule was decided on the wrong type. Now `Started` (the key) does
/// not cross, and says why on the key's own name, while `Queued` (the app's
/// `Pending`) crosses with a derived codec.
#[test]
fn a_follow_up_payload_type_is_resolved_by_its_module_not_its_bare_name() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-follow-bare-name", &[]);
    assert!(
        !log.contains("type mismatch"),
        "the follow-up codecs must type-check:\n{log}"
    );
    assert!(
        log.contains(
            "`Started` (argument 1: `Std.Crypto.Cpace.Pending` is key material the device keeps"
        ),
        "the key-on-wire rule is decided on the stdlib key type:\n{log}"
    );
    let shared = split_file(&proj, "shared/Shared.sky");
    assert!(
        !shared.contains("SpaFollowStartedReq"),
        "the key never gets a wire record:\n{shared}"
    );
    assert!(
        shared.contains("type alias SpaFollowQueuedReq")
            && shared.contains("a0 : Result Error Pending")
            && shared.contains("autoPendingCodec_"),
        "the app's own `Pending` crosses with a derived codec:\n{shared}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// A device key that a continuation would carry to the client is still
/// refused: the key-on-wire rule reads the resolved identity
/// (`Sky.Core.Secret.Secret`), so resolving by module does not open a way
/// around it.
#[test]
fn a_device_key_on_a_continuation_is_still_refused() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app(
        "spa-key-continuation",
        r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Secret as Secret exposing (Secret)
import Sky.Core.Task as Task
import Sky.Core.Time as Time
import Std.App as App
import Std.Ui as Ui


type alias Model =
    { key : Maybe Secret
    , out : String
    }


type Msg
    = Fetch
    | Revealed (Result Error Secret)


init : () -> ( Model, Cmd Msg )
init _ =
    ( { key = Nothing, out = "" }, Cmd.none )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Fetch ->
            ( model, Cmd.perform (Time.sleep 1 |> Task.map (\_ -> Secret.fromString "k")) Revealed )

        Revealed (Ok k) ->
            ( { model | key = Just k, out = "revealed" }, Cmd.none )

        Revealed (Err _) ->
            ( { model | out = "failed" }, Cmd.none )


main =
    App.run
        (App.app
            { init = init
            , update = update
            , view = \m -> Ui.column [] [ Ui.text ("OUT=" ++ m.out), Ui.button [] { onPress = Just Fetch, label = Ui.text "fetch" } ]
            , subscriptions = \_ -> Sub.none
            }
            |> App.withNotFound ()
            |> App.withClientCrypto
        )
"#,
    );
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "a key on the wire must fail:\n{log}");
    assert!(
        log.contains("`Sky.Core.Secret.Secret` is key material the device keeps"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// Std.Nav in a SERVER arm: the server evaluates the command of the outcome it
/// took and the answer carries the navigation back (returned browser commands,
/// wire v2). The client runs it after the answer renders, as Sky.Live runs it
/// when the update returns. No navigation source is copied into the client: it
/// may use a value only the server has (`Open` matches `Ok f` on a server read
/// and navigates to a URL built from `f`). The browser behaviour is driven by
/// `scripts/nav-e2e.sh`.
#[test]
fn a_server_arm_navigation_returns_with_the_answer() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("nav-cmds", &[]);
    assert!(
        log.contains("server branches (→ RPC): Save")
            && log.contains("client branches (local): Navigated, GotFragment, Go, Home, Frag, Clear, Saved, Evil"),
        "a navigation alone keeps an arm in the client:\n{log}"
    );
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("SpaLib_.rpcScrollHold saveReqCodec saveRespCodec \"/_rpc/Save\"")
            && front.contains("SpaLib_.rpcScrollHold openReqCodec openRespCodec \"/_rpc/Open\""),
        "a navigating server arm holds and returns its commands:\n{front}"
    );
    assert!(
        !front.contains("Nav.pushUrl \"/about\" ], Spa.")
            && !front.contains("\"/about?form=\" ++ f.id"),
        "no server navigation source is copied into the client:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// M-1: an arm that hands the whole model to a helper returning `( model,
/// Cmd.perform serverTask ToMsg )` writes the whole model AND has a follow-up.
/// The response holds the model's fields plus `spaFollow_`, so the client folds
/// the fields back instead of taking the response as the model. The frontend
/// used to fail to build (`record has unknown field(s) … spaFollow_`); it built
/// on v0.26.1.
#[test]
fn a_whole_model_write_with_a_follow_up_builds() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-whole-model-follow", &[]);
    let front = split_file(&proj, "frontend/src/Main.sky");
    // `AskServer` writes a server value, so it holds and takes the server's
    // whole Model back from the response, where it rides as one embedded
    // record beside `spaFollow_` (v0.32.2, #350: before, each field was folded
    // back one at a time). `Ask`'s model write runs in the client (v0.28.0: an
    // async arm through a helper), so its `Applied` arm applies no write-set.
    let held = frontend_arm(&front, "AppliedAskServer (Ok resp)");
    assert!(
        held.contains("( resp.spaWholeModel_, SpaCmd_.none )")
            && !held.contains("resp.draft")
            && !front.contains("( resp, SpaCmd_.none )"),
        "the whole-model follow-up response is taken back as the embedded Model:\n{front}"
    );
    let asked = frontend_arm(&front, "AppliedAsk (Ok resp)");
    assert!(
        !asked.contains("resp.draft") && arm_rpc_kind(frontend_arm(&front, "Ask text")) == "async",
        "`Ask` is async and applies no server write-set:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// POST `body` to `path` with extra `headers`; returns (status, response
/// headers lower-cased, body).
fn curl_post_with_headers(
    port: u16,
    path: &str,
    body: &str,
    headers: &[&str],
) -> (u32, String, String) {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-s",
        "-i",
        "-X",
        "POST",
        "-H",
        "Content-Type: application/json",
    ]);
    for h in headers {
        cmd.args(["-H", h]);
    }
    let out = cmd
        .args(["-d", body, &format!("http://127.0.0.1:{port}{path}")])
        .output()
        .expect("curl");
    let text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    let (head, body) = text.split_once("\n\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, head.to_ascii_lowercase(), body.to_string())
}

/// E-4 (the generator half; the runtime is S2's): the split stamps a
/// wire-schema hash into the backend (`Spa_setWireHash` at boot) and the page
/// (`<meta name="sky-wire">` in the static index), and a follow-up branch
/// answers a pre-v0.27 page (no `X-Sky-Wire`) by running the server-runnable
/// follow-ups inline, so nothing runs twice.
/// - a request for another wire hash gets 409 + `X-Sky-Status: reload`;
/// - a current request answers the follow-up for the client to run;
/// - a header-less (legacy) request runs it on the server and answers none.
#[test]
#[cfg(unix)]
fn the_wire_hash_and_legacy_follow_ups_are_generated() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-whole-model-follow", &[]);
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let front_toml = split_file(&proj, "frontend/sky.toml");
    let wire = front_toml
        .lines()
        .find_map(|l| l.trim().strip_prefix("wire = \""))
        .map(|w| w.trim_end_matches('"').to_string())
        .unwrap_or_else(|| panic!("the frontend records its wire hash:\n{front_toml}"));
    let back = split_file(&proj, "backend/src/Main.sky");
    assert!(
        back.contains(&format!("spaSetWireHash_ \"{wire}\"")),
        "the backend sets the same hash at boot:\n{back}"
    );
    let index = split_file(&proj, "frontend/dist/index.html");
    assert!(
        index.contains(&format!("<meta name=\"sky-wire\" content=\"{wire}\" />")),
        "the page carries the hash:\n{index}"
    );
    let (_child, port) = start_split_backend(&proj);
    let body = r#"{"draft":"","notice":"","text":"hi"}"#;
    // One open page; only the wire hash it sends differs.
    let mut tab = open_tab(&proj, port, "/");
    tab.wire = "0000000000000000".into();
    let a = tab.rpc("Ask", body, &[]);
    let (code, head) = (a.status, a.head());
    assert_eq!(code, 409, "another wire hash is told to reload:\n{head}");
    assert!(head.contains("x-sky-status: reload"), "{head}");
    tab.wire = wire.clone();
    let a = tab.rpc("Ask", body, &[]);
    let (code, current) = (a.status, a.body);
    assert_eq!(code, 200, "{current}");
    let v: serde_json::Value = serde_json::from_str(&current).expect("json");
    assert!(
        v["spaFollow_"]
            .as_str()
            .is_some_and(|f| f.contains("Submitted")),
        "a current client runs the follow-up itself: {current}"
    );
    // A page that sends no wire hash (a pre-v0.27 client), with the page's
    // token and tags.
    let mut legacy_tab = open_tab(&proj, port, "/");
    legacy_tab.wire = String::new();
    let a = legacy_tab.rpc("Ask", body, &[]);
    let (code, legacy) = (a.status, a.body);
    assert_eq!(code, 200, "{legacy}");
    let v: serde_json::Value = serde_json::from_str(&legacy).expect("json");
    assert_eq!(
        v["spaFollow_"].as_str(),
        Some("[]"),
        "a legacy page gets no follow-up to run a second time: {legacy}"
    );
    assert_ne!(
        v["notice"].as_str(),
        Some("sending"),
        "the follow-up ran on the server for the legacy page: {legacy}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// D6: a legacy request (no `X-Sky-Wire`) runs the follow-ups on the server,
/// so its answer must carry what they wrote. `AskServer` writes only `draft`
/// and its follow-up `Submitted` writes `notice`: the answer used to hold the
/// first arm's write-set alone, so the follow-up's `notice` was lost.
#[test]
#[cfg(unix)]
fn a_legacy_follow_up_answer_carries_the_follow_up_writes() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build(
        "spa-whole-model-follow",
        &[(
            "src/Main.sky",
            "        AskServer ->\n            submit { model | draft = serverDraft }\n",
            "        AskServer ->\n            ( { model | draft = serverDraft }, Cmd.perform (submitS serverDraft) Submitted )\n",
        )],
    );
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let front = split_file(&proj, "frontend/src/Main.sky");
    let held = frontend_arm(&front, "AppliedAskServer (Ok resp)");
    assert!(
        !held.contains("resp.notice"),
        "a current client applies only the first arm's write-set:\n{front}"
    );
    let (_child, port) = start_split_backend(&proj);
    let body = r#"{"draft":"","notice":""}"#;
    // A page that sends no wire hash, with the page's token and tags.
    let mut tab = open_tab(&proj, port, "/");
    tab.wire = String::new();
    let a = tab.rpc("AskServer", body, &[]);
    let (code, legacy) = (a.status, a.body);
    assert_eq!(code, 200, "{legacy}");
    let v: serde_json::Value = serde_json::from_str(&legacy).expect("json");
    assert_eq!(v["spaFollow_"].as_str(), Some("[]"), "{legacy}");
    assert_eq!(v["draft"].as_str(), Some("from the server"), "{legacy}");
    assert!(
        v["notice"]
            .as_str()
            .is_some_and(|n| n.ends_with("from the server")),
        "the legacy answer carries the follow-up's write: {legacy}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// F1: a fully client-local routed app (`App.web`, a `Std.Html` view, no
/// server arm) serves every route on `--target web:app`, as the docs say: a
/// path that matches a route is 200 with the server-rendered first paint, an
/// unknown path is the NotFound page with 404. The backend used to be
/// static-only, so `GET /about` was the file server's plain 404.
#[test]
#[cfg(unix)]
fn a_client_only_routed_app_serves_its_deep_routes() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-client-routes", &[]);
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (_child, port) = start_split_backend(&proj);
    let root = curl_body_p(port, "/").unwrap_or_default();
    assert!(
        root.contains("Counter page"),
        "GET / renders the root:\n{root}"
    );
    let (code, _) = curl_status_ctype(port, "/about").unwrap_or((0, String::new()));
    assert_eq!(code, 200, "GET /about matches a route");
    let about = curl_body_p(port, "/about").unwrap_or_default();
    assert!(
        about.contains("data-sky-ssr") && about.contains("About this app"),
        "GET /about renders the About page:\n{about}"
    );
    let (code, _) = curl_status_ctype(port, "/nowhere").unwrap_or((0, String::new()));
    assert_eq!(code, 404, "an unknown path is the NotFound page with 404");
    let missing = curl_body_p(port, "/nowhere").unwrap_or_default();
    assert!(
        missing.contains("No such page"),
        "an unknown path renders the NotFound page:\n{missing}"
    );
    let asset = curl_status_ctype(port, "/wasm_exec.js").map(|(c, _)| c);
    assert_eq!(asset, Some(200), "the assets are still served");
    let _ = std::fs::remove_dir_all(&proj);
}

/// D7: a user `type Route` in its own module, used as the page type of an
/// `App.app` web:app app with `App.withRoutes`, never clashes with the stdlib
/// `App.Route`. The route table sits next to the type and is annotated
/// `List (App.Route Route)`, which the checker used to read as the app's own
/// `Route`. The app builds and serves each route.
#[test]
#[cfg(unix)]
fn a_user_route_type_in_its_own_module_builds_and_serves_its_routes() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-route-module", &[]);
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let (_child, port) = start_split_backend(&proj);
    let home = curl_status_ctype(port, "/").map(|(c, _)| c);
    assert_eq!(home, Some(200), "GET / serves the Home route");
    let post = curl_body_p(port, "/blog/hello").unwrap_or_default();
    assert!(
        post.contains("data-sky-ssr") && post.contains("hello"),
        "GET /blog/hello renders the Post route:\n{post}"
    );
    let err = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/server.err"))
        .unwrap_or_default();
    assert!(
        !err.contains("panic") && !err.contains("interface conversion"),
        "the backend must not panic:\n{err}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A server arm whose navigation a helper returns builds: the server evaluates
/// the actual command (the helper included) and returns the navigation as
/// data. It used to be refused, because the split copied navigation source
/// into the client.
#[test]
fn a_server_arm_navigation_through_a_helper_returns_with_the_answer() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build(
        "nav-cmds",
        &[
            (
                "src/Main.sky",
                "                  , Nav.pushUrl \"/about\"\n",
                "                  , goAbout\n",
            ),
            (
                "src/Main.sky",
                "\n\nbutton : String",
                "\n\ngoAbout : Cmd Msg\ngoAbout =\n    Nav.pushUrl \"/about\"\n\n\nbutton : String",
            ),
        ],
    );
    assert!(
        !log.contains("could not isolate"),
        "a helper-built server navigation is returned, never refused:\n{log}"
    );
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        !front.contains("Cmd.batch [ goAbout")
            && front.contains("SpaLib_.rpcScrollHold saveReqCodec saveRespCodec \"/_rpc/Save\""),
        "the helper call stays on the server:\n{front}"
    );
    if required(Need::Go, have_go()) {
        assert!(out.status.success(), "the web:app build failed:\n{log}");
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// The split's analysis loads a path dependency as the build does: as app
/// code, type-checked and reported under its own path. A type error in the
/// package stops `sky spa-split` there, never in the synthesised client or at
/// run time.
#[test]
fn a_type_error_in_a_path_dependency_stops_the_split_at_its_own_file() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let root = scratch();
    let _ = std::fs::remove_dir_all(&root);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-path-dep-record"),
        &root,
    );
    let lib = root.join("lib/src/Geo/Shape.sky");
    let src = std::fs::read_to_string(&lib).unwrap();
    assert_eq!(src.matches("{ p | x = p.x + d }").count(), 1);
    std::fs::write(
        &lib,
        src.replace("{ p | x = p.x + d }", "{ p | x = p.x ++ \"x\" }"),
    )
    .unwrap();
    let out = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out"])
        .arg(root.join("split"))
        .current_dir(root.join("app"))
        .output()
        .expect("run sky spa-split");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "a broken path package must stop the split:\n{log}"
    );
    assert!(
        log.contains("../lib/src/Geo/Shape.sky:17:") && log.contains("[E2001]"),
        "the error is reported in the package's own file:\n{log}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `GET /_sky/sub` with NO `subscriptions` function the generator can find:
/// the backend has nothing to authorise a topic against, so it refuses every
/// topic (fail closed) and `sky spa-split` warns. The push fixture's own
/// `subscriptions` names "count"; renamed to `subs`, the same app must answer
/// 403 for "count" rather than stream it.
#[test]
#[cfg(unix)]
fn sub_endpoint_refuses_every_topic_when_subscriptions_cannot_be_found() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    let fixture_dir = push_fixture_entry()
        .parent()
        .and_then(|p| p.parent())
        .unwrap()
        .to_path_buf();
    copy_tree(&fixture_dir, &proj);
    let main_path = proj.join("src/Main.sky");
    let src = std::fs::read_to_string(&main_path).unwrap();
    let renamed = src
        .replace(
            "subscriptions : Model -> Sub Msg\nsubscriptions _ =",
            "subs : Model -> Sub Msg\nsubs _ =",
        )
        .replace(
            "            , subscriptions = subscriptions\n",
            "            , subscriptions = subs\n",
        );
    assert_ne!(src, renamed, "the fixture's subscriptions must be renamed");
    std::fs::write(&main_path, renamed).unwrap();

    let out = proj.join(".split-out");
    let output = Command::new(SKY)
        .args([
            "spa-split",
            main_path.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "sky spa-split must succeed:\n{log}"
    );
    assert!(
        log.contains("refuses every topic"),
        "sky spa-split must warn that /_sky/sub refuses every topic:\n{log}"
    );
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("subHandler _ =")
            && back.contains("SpaServer_.withStatus 403")
            && !back.contains("spaSubAllowsTopic_"),
        "with no subscriptions the handler must refuse without consulting a Sub:\n{back}"
    );
    assert!(
        back.contains("SpaServer_.api \"GET /_sky/sub\" subHandler"),
        "the endpoint stays mounted (a client that subscribes gets a 403, not a 404):\n{back}"
    );

    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    let backend_dir = out.join("backend");
    let build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&backend_dir)
        .output()
        .expect("run sky build (backend)");
    assert!(
        build.status.success(),
        "the backend must build:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let port = free_port();
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the backend");
    assert!(
        wait_for_spa_backend(&log_path, 80),
        "the backend never reported listening on :{port}"
    );
    let count = curl_req(port, "GET", "/_sky/sub?topic=count", &[], None, "2");
    let other = curl_req(port, "GET", "/_sky/sub?topic=anything", &[], None, "2");
    drop(child);
    let _ = std::fs::remove_dir_all(&proj);
    assert_eq!(
        count.0, 403,
        "a topic the app's (unfound) subscriptions would name is refused: {count:?}"
    );
    assert_eq!(other.0, 403, "every other topic is refused: {other:?}");
}

/// Build and RUN `tests/fixtures/spa-followup-internal` (`--target web:app`):
/// `POST /_rpc/Bump` must answer with `Bump`'s write (`count = 1`) AND its
/// follow-up `Tracked` under its own tag, which the client decodes. Before the
/// fix `Tracked` (also reached inside the `Save` server chain) was encoded as an
/// empty tag `["",""]`, the client refused it and kept the old model: count
/// stayed 0 (the downstream "Add to basket" regression). Go-gated.
#[test]
#[cfg(unix)]
fn a_follow_up_also_reached_by_a_server_chain_crosses_and_the_write_applies() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-followup-internal"),
        &proj,
    );
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let back_dir = proj.join(".skyapp/web-app/.split/backend");
    std::fs::copy(proj.join("sky.toml"), back_dir.join("sky.toml")).ok();
    let port = free_port();
    let log_path = back_dir.join("server.log");
    let child = ChildGroup::spawn(
        Command::new(back_dir.join("sky-out/app"))
            .current_dir(&back_dir)
            .env("PORT", port.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&log_path).unwrap())
            .stderr(std::fs::File::create(back_dir.join("server.err")).unwrap()),
    )
    .expect("start the backend");
    assert!(
        wait_for_spa_backend(&log_path, 120),
        "the backend did not start"
    );
    // A current client (E-4 wire header): the follow-up comes back for it.
    let mut tab = open_tab(&proj, port, "/");
    let a = tab.rpc("/_rpc/Bump?rid=t-1", "{\"count\":0}", &[]);
    let (code, body) = (a.status, a.body);
    drop(child);
    let _ = std::fs::remove_dir_all(&proj);
    assert_eq!(code, 200, "POST /_rpc/Bump must answer:\n{body}");
    assert!(
        body.contains("\"count\":1"),
        "Bump's write must come back:\n{body}"
    );
    assert!(
        body.contains("Tracked") && !body.contains("[\\\"\\\",\\\"\\\"]"),
        "the follow-up must carry its own tag, never an empty one:\n{body}"
    );
}

/// Build and RUN `tests/fixtures/spa-followup-payload-defaults` (`--target
/// web:app`). The follow-up Msgs `Got` (sent back by the `Fetch` arm's
/// command) and `GotVia` (sent back by a command the split cannot read) carry
/// a record whose `Codec.auto` codec needs a default for every field: aliases
/// of `Int` (one through a second alias, one from another module), a `Dict`,
/// a `Set`, a `Char`, a tuple, an anonymous record, an alias of a record alias
/// and a union with no nullary constructor whose payloads are aliases. Before
/// v0.33.0 the split had no default for an `Int` alias, a `Dict` or a `Set`
/// ("no synthesisable default"), so the record had no wire codec: `Got` ran on
/// the server inside the RPC and `GotVia` was dropped. A payload of an alias
/// type lowered to Go `any` and did not read back. Now both cross to the
/// client, and each RPC answer carries the follow-up with every field. Go-gated.
#[test]
#[cfg(unix)]
fn a_follow_up_payload_of_int_aliases_and_a_dict_crosses_to_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-followup-payload-defaults", &[]);
    assert!(
        !log.contains("no synthesisable default") && !log.contains("no auto-derivable blank"),
        "every payload field has a default:\n{log}"
    );
    assert!(
        log.contains("client branches (local): Got, GotVia"),
        "both follow-ups run in the client:\n{log}"
    );
    assert!(
        !log.contains("run on the server inside the RPC")
            && !log.contains("do not cross to the client"),
        "no follow-up stays on the server:\n{log}"
    );
    let shared = split_file(&proj, "backend/src/Shared.sky");
    for default in [
        "count = 0",
        "total = 0",
        "level = 0",
        "counts = SpaDict_.empty",
        "tags = SpaSet_.empty",
        "letter = ' '",
        "pair = ( 0, \"\" )",
        "shape = (Circle 0.0)",
    ] {
        assert!(
            shared.contains(default),
            "the blank holds `{default}`:\n{shared}"
        );
    }
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let back_dir = proj.join(".skyapp/web-app/.split/backend");
    std::fs::copy(proj.join("sky.toml"), back_dir.join("sky.toml")).unwrap();
    let (child, port) = start_split_backend(&proj);
    let mut tab = open_tab(&proj, port, "/");
    let fetch = tab.rpc("/_rpc/Fetch?rid=t-1", "{\"note\":\"\",\"seen\":0}", &[]);
    let via = tab.rpc("/_rpc/FetchVia?rid=t-2", "{\"note\":\"\",\"seen\":0}", &[]);
    drop(child);
    let _ = std::fs::remove_dir_all(&proj);
    for (name, follow, a) in [("Fetch", "Got", &fetch), ("FetchVia", "GotVia", &via)] {
        assert_eq!(a.status, 200, "POST /_rpc/{name} must answer:\n{a:?}");
        // The follow-up rides as JSON text inside the JSON answer: drop the
        // escapes to read its fields.
        let body = a.body.replace('\\', "");
        assert!(
            body.contains(follow),
            "the answer of {name} carries the follow-up {follow}:\n{}",
            a.body
        );
        for field in [
            "\"count\":3",
            "\"total\":4",
            "\"level\":5",
            "\"counts\":{\"k\":6}",
            "\"tags\":[\"a\",\"b\"]",
            "\"shape\":{\"tag\":\"Rect\",\"v0\":14",
            "\"ranked\":{\"tag\":\"Ranked\",\"v0\":18}",
            "\"tier\":\"Pro\"",
            "\"pos\":{\"x\":16,\"y\":17}",
        ] {
            assert!(
                body.contains(field),
                "the {follow} payload carries {field}:\n{}",
                a.body
            );
        }
    }
}

/// A Sky.Spa backend with no signed session keeps no server-side session, and
/// its boot log says so. Found in production: a Std.App `web:app` with
/// `App.withConfig (WebConfig { App.webDefaults | … })`, `[live] store =
/// "postgres"` and `[database] embedded = true` logged only
/// `[sky.live] session store: memory (ttl=30m0s)`, and the operator read it as
/// the app ignoring both `[live] store` and `SKY_LIVE_STORE`. That line was the
/// inline console's own in-process memory store (`subapp_inprocess.go`), printed
/// with the app's banner; the backend itself never opens a session store, so it
/// printed nothing. Now the console names itself, and the backend reports that
/// the configured store is not used.
#[test]
#[cfg(unix)]
fn a_spa_backend_without_a_session_says_its_store_is_unused() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build(
        "spa-deeplink",
        &[
            (
                "sky.toml",
                "target = \"web:app\"\n",
                "target = \"web:app\"\n\n[live]\nstore = \"postgres\"\n",
            ),
            (
                "src/Main.sky",
                "|> App.withNotFound NotFoundPage",
                "|> App.withNotFound NotFoundPage\n        \
                 |> App.withConfig (App.WebConfig { App.webDefaults | inputMode = Just \"debounce\" })",
            ),
        ],
    );
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let back = split_file(&proj, "backend/src/Main.sky");
    assert!(
        back.contains("spaSessionBoot_ False"),
        "a backend with no session reports its store at boot:\n{back}"
    );

    let port = free_port();
    let dir = proj.join(".skyapp/web-app/.split/backend");
    let stdout = dir.join("server.log");
    let stderr = dir.join("server.err");
    let _child = ChildGroup::spawn(
        Command::new(dir.join("sky-out/app"))
            .current_dir(&dir)
            .env("PORT", port.to_string())
            .env("ENV", "production")
            .env("SKY_CONSOLE_AUTH", "token")
            .env("SKY_CONSOLE_TOKEN", "0123456789abcdef0123456789abcdef")
            .env("SKY_ADMIN_TOKEN", "0123456789abcdef0123456789abcdef")
            .env("SKY_LIVE_STORE", "postgres")
            .env(
                "DATABASE_URL",
                "postgres://nobody@127.0.0.1:1/none?sslmode=disable",
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap()),
    )
    .expect("start the split backend");
    assert!(
        wait_for_spa_backend(&stdout, 120),
        "the split backend did not start:\n{}\n{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    let both = format!(
        "{}{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    assert!(
        !both.contains("[sky.live] session store: "),
        "a store line reads as the app's own store, but this backend has none:\n{both}"
    );
    assert!(
        both.contains("[sky.live] sub-app /_sky/console session store: memory"),
        "the console's store line names the console:\n{both}"
    );
    assert!(
        both.contains("[sky.spa] session store: none.")
            && both.contains(
                "The session store \"postgres\", set by SKY_LIVE_STORE in the environment, is not used."
            ),
        "the backend says it keeps no session and names the unused store and its source:\n{both}"
    );
}

/// v0.27.5: the unused-store line names WHO set the store. A production
/// Std.App web:app (no `[live]` section in sky.toml, no SKY_LIVE_STORE in the
/// environment, run under ENV=production) logged
/// `[live] store / SKY_LIVE_STORE ("postgres") is not used.` The value came
/// from the app's own top-level `config` binding,
/// `Config.withSessions SharedWithDatabase`, which the split backend carries
/// and applies through the generated `rt.ApplyConfig(Main_config())`. The line
/// named sky.toml and the environment, so the operator searched both and found
/// nothing. This builds that exact shape and asserts the line names the
/// builder.
#[test]
#[cfg(unix)]
fn a_spa_backend_names_the_config_binding_that_set_an_unused_store() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build(
        "spa-deeplink",
        &[
            (
                "src/Main.sky",
                "import Std.App as App\n",
                "import Std.App as App\nimport Sky.Config as Config exposing (Sessions(..))\n",
            ),
            (
                "src/Main.sky",
                "\n\nmain =\n",
                "\n\nconfig : Config.Config\nconfig =\n    Config.default |> Config.withSessions SharedWithDatabase\n\n\nmain =\n",
            ),
        ],
    );
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let main_go =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/backend/sky-out/main.go"))
            .unwrap_or_default();
    assert!(
        main_go.contains("rt.ApplyConfig(Main_config())"),
        "the split backend applies the app's `config` binding:\n{main_go}"
    );

    let port = free_port();
    let dir = proj.join(".skyapp/web-app/.split/backend");
    let stdout = dir.join("server.log");
    let stderr = dir.join("server.err");
    let _child = ChildGroup::spawn(
        Command::new(dir.join("sky-out/app"))
            .current_dir(&dir)
            .env("PORT", port.to_string())
            .env("ENV", "production")
            .env("SKY_CONSOLE_AUTH", "off")
            .env_remove("SKY_LIVE_STORE")
            .env_remove("SKY_LIVE_STORE_PATH")
            .env(
                "DATABASE_URL",
                "postgres://nobody@127.0.0.1:1/none?sslmode=disable",
            )
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap()),
    )
    .expect("start the split backend");
    assert!(
        wait_for_spa_backend(&stdout, 120),
        "the split backend did not start:\n{}\n{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    let both = format!(
        "{}{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    assert!(
        both.contains("[sky.spa] session store: none.")
            && both.contains(
                "The session store \"postgres\", set by Sky.Config.withSessions in the app's `config`, is not used."
            ),
        "the line names the app's `config` binding as the source of the store:\n{both}"
    );
    assert!(
        !both.contains("[live] store / SKY_LIVE_STORE"),
        "the line names sky.toml and the environment, which did not set the store:\n{both}"
    );
}

/// How many record codec chains in `shared` (a `Codec.object` through the next
/// blank line) name every field in `fields`.
fn codec_chains_with_fields(shared: &str, fields: &[&str]) -> usize {
    shared
        .split("\n\n")
        .filter(|chunk| chunk.contains("SpaCodec_.object"))
        .filter(|chunk| {
            fields
                .iter()
                .all(|f| chunk.contains(&format!("SpaCodec_.field \"{f}\" .{f} ")))
        })
        .count()
}

/// The whole-model wire app for the dedupe tests: every server branch passes the
/// model (or a value derived from it) to a helper that does a pure-typed server
/// read, so each request carries the WHOLE model; `Tag1`/`Tag2` share one Msg-arg
/// shape, `Label` and `SetScale` have their own (`SetScale scale` collides with
/// the Model's `scale` field).
const WHOLE_MODEL_WIRE_APP: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.System as System
import Sky.Core.String as String
import Std.Spa as Spa
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui
import Std.Html exposing (Html)


type alias Model =
    { n : Int
    , scale : Int
    , log : String
    }


type Msg
    = Bump
    | Save1
    | Save2
    | Save3
    | Tag1 Int
    | Tag2 Int
    | Label String
    | SetScale Int


init : () -> ( Model, Cmd Msg )
init _ =
    ( { n = 0, scale = 1, log = "" }, Cmd.none )


recompute : Model -> Model
recompute m =
    { m | log = System.getenvOr "SKY_WIRE_DEDUPE_UNSET_" (String.fromInt (m.n * m.scale)) }


stampLog : String -> Model -> Model
stampLog s m =
    { m | log = System.getenvOr "SKY_WIRE_DEDUPE_UNSET_" (s ++ String.fromInt m.n) }


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Bump ->
            ( { model | n = model.n + 1 }, Cmd.none )

        Save1 ->
            ( recompute model, Cmd.none )

        Save2 ->
            ( recompute { model | n = model.n + 1 }, Cmd.none )

        Save3 ->
            ( recompute (recompute model), Cmd.none )

        Tag1 k ->
            ( recompute { model | n = k }, Cmd.none )

        Tag2 k ->
            ( recompute { model | n = k + 1 }, Cmd.none )

        Label s ->
            ( stampLog s model, Cmd.none )

        SetScale scale ->
            ( recompute { model | scale = scale }, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout []
        (Ui.column [ Ui.spacing 8 ]
            [ Ui.text (String.fromInt model.n ++ " " ++ model.log)
            , Ui.button [] { onPress = Just Bump, label = Ui.text "bump" }
            , Ui.button [] { onPress = Just Save1, label = Ui.text "s1" }
            , Ui.button [] { onPress = Just Save2, label = Ui.text "s2" }
            , Ui.button [] { onPress = Just Save3, label = Ui.text "s3" }
            , Ui.button [] { onPress = Just (Tag1 4), label = Ui.text "t1" }
            , Ui.button [] { onPress = Just (Tag2 4), label = Ui.text "t2" }
            , Ui.button [] { onPress = Just (Label "x"), label = Ui.text "l" }
            , Ui.button [] { onPress = Just (SetScale 3), label = Ui.text "sc" }
            ]
        )


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


main : Task Error ()
main =
    Spa.app
        (Spa.config
            { init = init
            , update = update
            , view = view
            , subscriptions = subscriptions
            }
        )
"#;

/// Build speed (generated wire size): every server branch that reads or writes
/// the whole Model used to get its own request/response record with a full
/// `Codec.object … |> Codec.field …` chain over EVERY Model field, so `Shared`
/// grew with branches × fields and both legs type-checked and lowered each
/// chain (a 100-branch app spent 31 s in typecheck and 35 s in lowering). The
/// Model's fields are now declared once (`SpaModelWire_`); a whole-model branch
/// with Msg args embeds it (`Codec.inline`), and records with the same ordered
/// field list share one declaration. The wire JSON is unchanged: the e2e leg
/// posts the FLAT JSON the previous compiler's client sent and reads back the
/// same flat response.
#[test]
fn whole_model_branches_share_one_model_wire_codec() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app("spa-wire-dedupe", WHOLE_MODEL_WIRE_APP);
    let out = proj.join(".split");
    let status = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out", ".split"])
        .current_dir(&proj)
        .status()
        .expect("run sky spa-split");
    assert!(status.success(), "sky spa-split should succeed");
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();

    // Five whole-model requests (Save2, Save3, Tag1, Tag2, SetScale), ONE
    // field list for the Model.
    assert_eq!(
        codec_chains_with_fields(&shared, &["log", "n", "scale"]),
        1,
        "the Model's fields must be declared once in Shared, not once per \
         whole-model branch:\n{shared}"
    );
    assert!(
        shared.contains("type alias SpaModelWire_ =")
            && shared.contains("|> SpaCodec_.inline .spaWholeModel_ spaModelWireFields_")
            && shared.contains("type alias Save2Req =\n    SpaModelWire_"),
        "whole-model requests share the one Model wire:\n{shared}"
    );
    // Same ordered shape → one declaration, the repeat is an alias.
    assert!(
        shared.contains("type alias Tag2Req =\n    Tag1Req")
            && shared.contains("tag2ReqCodec =\n    tag1ReqCodec"),
        "Tag2's request has Tag1's shape and must alias it:\n{shared}"
    );
    for req in ["Save2Req", "Save3Req", "Tag1Req", "Tag2Req", "SetScaleReq"] {
        let fields = wire_record_fields(&shared, req);
        for field in ["n :", "scale :", "log :"] {
            assert!(
                fields.contains(field),
                "{req} must still carry the whole model (`{field}`):\n{fields}"
            );
        }
    }
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    assert!(
        front.contains("{ spaWholeModel_ = model, spaMsgArg_scale = scale }"),
        "SetScale sends the model plus the collision-renamed arg:\n{front}"
    );

    // ── Go-gated e2e: the server reads the same flat JSON and answers it. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }

    // The CLIENT leg encodes the request the server reads. Build the request
    // expression each `rpcHold` in the generated frontend writes (the
    // `spaWholeModel_` embed for Tag1/Tag2/SetScale), encode it with the
    // generated Shared codec in a native probe, and compare the bytes with the
    // flat JSON the previous compiler's client sent.
    let client_cases = [
        ("Save2", r#"{"log":"z","n":2,"scale":3}"#),
        ("Tag1", r#"{"log":"","n":2,"scale":3,"k":5}"#),
        ("Tag2", r#"{"log":"","n":2,"scale":3,"k":5}"#),
        ("Label", r#"{"n":2,"s":"a"}"#),
        (
            "SetScale",
            r#"{"log":"","n":2,"scale":3,"spaMsgArg_scale":7}"#,
        ),
    ];
    let mut encodes = Vec::new();
    for (msg, _) in &client_cases {
        let call = format!("\"/_rpc/{msg}\" ");
        let at = front
            .find(&call)
            .unwrap_or_else(|| panic!("the frontend posts {msg}:\n{front}"));
        let rest = &front[at + call.len()..];
        let end = rest
            .find(&format!(" Applied{msg}"))
            .unwrap_or_else(|| panic!("the {msg} request ends at Applied{msg}:\n{rest}"));
        let codec = {
            let mut c = msg.chars();
            let first = c.next().unwrap().to_ascii_lowercase();
            format!("{first}{}ReqCodec", c.as_str())
        };
        // Save2 sends a model whose `log` is "z"; the rest send log "".
        let log = if *msg == "Save2" { "z" } else { "" };
        encodes.push(format!(
            "enc{msg} : String\nenc{msg} =\n    let\n        model =\n            {{ log = \"{log}\", n = 2, scale = 3 }}\n\n        k =\n            5\n\n        s =\n            \"a\"\n\n        scale =\n            7\n    in\n    Codec.toJson {codec} {}\n\n\n",
            &rest[..end]
        ));
    }
    let probe_dir = proj.join("client-probe");
    std::fs::create_dir_all(probe_dir.join("src")).unwrap();
    std::fs::write(
        probe_dir.join("sky.toml"),
        "name = \"client-probe\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
    )
    .unwrap();
    std::fs::copy(
        out.join("frontend/src/Shared.sky"),
        probe_dir.join("src/Shared.sky"),
    )
    .unwrap();
    // The SSR `sky-model` seed and the client's saved model are
    // `Codec.toJson (Codec.auto m) m` of the app's Model. Go lowering gives
    // every record alias with one field set one struct, declared in the order
    // of the first alias it meets, and `Codec.auto` writes keys in struct
    // order. A wire record with the Model's fields declared in chain order
    // (`log` first) re-ordered the seed. The probe declares the Model in a
    // module that imports `Shared`, as an app's `Types` module does.
    let types_src = "module Types exposing (Model, encSeed)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Std.Codec as Codec\n\
         import Shared exposing (..)\n\n\n\
         type alias Model =\n    { n : Int\n    , scale : Int\n    , log : String\n    }\n\n\n\
         seedModel : Model\nseedModel =\n    { n = 2, scale = 3, log = \"\" }\n\n\n\
         encSeed : String\nencSeed =\n    Codec.toJson (Codec.auto seedModel) seedModel\n";
    let mut names: Vec<String> = client_cases
        .iter()
        .map(|(msg, _)| format!("enc{msg}"))
        .collect();
    names.push("encSeed".to_string());
    std::fs::write(
        probe_dir.join("src/Main.sky"),
        format!(
            "module Main exposing (main)\n\n\
             import Sky.Core.Prelude exposing (..)\n\
             import Sky.Core.String as String\n\
             import Std.Codec as Codec\n\
             import Std.Log exposing (println)\n\
             import Shared exposing (..)\n\
             import Types exposing (encSeed)\n\n\n\
             {}\
             main =\n    println (String.join \"\\n\" [ {} ])\n",
            encodes.join(""),
            names.join(", ")
        ),
    )
    .unwrap();
    std::fs::write(probe_dir.join("src/Types.sky"), types_src).unwrap();
    let probe = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&probe_dir)
        .output()
        .expect("run sky build (client probe)");
    assert!(
        probe.status.success(),
        "the client-encode probe must build:\n{}{}\n{}",
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr),
        std::fs::read_to_string(probe_dir.join("src/Main.sky")).unwrap_or_default()
    );
    let ran = Command::new(probe_dir.join("sky-out/app"))
        .current_dir(&probe_dir)
        .output()
        .expect("run the client-encode probe");
    let encoded = String::from_utf8_lossy(&ran.stdout).to_string();
    let lines: Vec<&str> = encoded.lines().collect();
    assert_eq!(
        lines.len(),
        client_cases.len() + 1,
        "one encoded request per case, then the seed:\n{encoded}"
    );
    assert_eq!(
        lines[client_cases.len()],
        r#"{"n":2,"scale":3,"log":""}"#,
        "the Model seed keeps the Model's declaration order"
    );
    for ((msg, want), got) in client_cases.iter().zip(lines) {
        assert_eq!(
            got, *want,
            "the client's {msg} request must encode to the flat JSON"
        );
    }

    // The frontend leg (wasm) compiles the `spaWholeModel_ = model` requests.
    let frontend = Command::new(SKY)
        .args(["build", "--target", "web", "src/Main.sky"])
        .current_dir(out.join("frontend"))
        .output()
        .expect("run sky build --target web (frontend)");
    assert!(
        frontend.status.success(),
        "the whole-model wire frontend must build to wasm:\n{}{}",
        String::from_utf8_lossy(&frontend.stdout),
        String::from_utf8_lossy(&frontend.stderr)
    );
    assert!(
        dist_has_wasm(&out.join("frontend/dist")),
        "the frontend build must stage a content-hashed main.<hash>.wasm"
    );

    let backend_dir = out.join("backend");
    let built = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&backend_dir)
        .output()
        .expect("run sky build (backend)");
    assert!(
        built.status.success(),
        "the whole-model wire backend must build:\n{}{}",
        String::from_utf8_lossy(&built.stdout),
        String::from_utf8_lossy(&built.stderr)
    );
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    let port = free_port();
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the whole-model wire backend");
    assert!(
        wait_for_spa_backend(&log_path, 80),
        "backend never reported listening on :{port}"
    );
    // One page presses its buttons in turn: each request carries the values
    // the server sent the page (§30: `n`, `scale` and `log` are written only by
    // server code, so they are signed values) and the Msg arguments the view
    // builds. Two Bumps and a SetScale reach n = 2, scale = 3, log = "6".
    let mut tab = SpaTab::open(port, "/", &split_dir_wire(&out)).0;
    for (path, req) in [
        ("/_rpc/Bump", r#"{"log":"","n":0,"scale":1}"#),
        ("/_rpc/Bump", r#"{"log":"","n":1,"scale":1}"#),
        (
            "/_rpc/SetScale",
            r#"{"log":"","n":2,"scale":1,"spaMsgArg_scale":3}"#,
        ),
    ] {
        let a = tab.rpc(path, req, &[]);
        assert_eq!(a.status, 200, "POST {path} {req}: {}", a.body);
    }
    // (path, flat request JSON as the previous compiler's client wrote it, the
    // exact flat response JSON).
    let cases = [
        (
            "/_rpc/Save2",
            r#"{"log":"6","n":2,"scale":3}"#,
            r#"{"log":"9","n":3}"#,
        ),
        (
            "/_rpc/Save3",
            r#"{"log":"9","n":3,"scale":3}"#,
            r#"{"log":"9"}"#,
        ),
        (
            "/_rpc/Tag1",
            r#"{"log":"9","n":3,"scale":3,"k":4}"#,
            r#"{"log":"12","n":4}"#,
        ),
        (
            "/_rpc/Tag2",
            r#"{"log":"12","n":4,"scale":3,"k":4}"#,
            r#"{"log":"15","n":5}"#,
        ),
        ("/_rpc/Label", r#"{"n":5,"s":"x"}"#, r#"{"log":"x5"}"#),
        (
            "/_rpc/SetScale",
            r#"{"log":"x5","n":5,"scale":3,"spaMsgArg_scale":3}"#,
            r#"{"log":"15","scale":3}"#,
        ),
    ];
    let mut results = Vec::new();
    for (path, req, _) in &cases {
        let a = tab.rpc(path, req, &[]);
        results.push(Some((a.status, a.body)));
    }
    // A request without a Model field is refused, not defaulted.
    let a = tab.rpc("/_rpc/Tag1", r#"{"log":"15","n":5,"k":4}"#, &[]);
    let missing = Some((a.status, a.body));
    drop(child);
    let _ = std::fs::remove_dir_all(&proj);
    for ((path, _, want), got) in cases.iter().zip(results) {
        let (code, body) = got.unwrap_or_else(|| panic!("POST {path} should return"));
        assert_eq!(code, 200, "POST {path}: body {body:?}");
        assert_eq!(body.trim(), *want, "POST {path} answered different JSON");
    }
    let (code, body) = missing.expect("POST /_rpc/Tag1 (missing field) should return");
    assert_ne!(
        code, 200,
        "a request missing `scale` must be refused: {body:?}"
    );
}

/// The whole-model app scaled to `n` field groups: Model fields `fK`, a pure
/// `EditK String` arm and a server `SaveK` arm (a pure-typed server read) that
/// hands the whole model to an opaque helper, so its request is the whole model.
fn scaled_whole_model_app(n: usize) -> String {
    let mut fields = String::from("    { base : String\n");
    let mut inits = String::from("base = \"\"");
    let mut ctors = String::from("    = Noop\n");
    let mut arms = String::from("        Noop ->\n            ( model, Cmd.none )\n\n");
    let mut buttons = Vec::new();
    for k in 1..=n {
        fields.push_str(&format!("    , f{k} : String\n"));
        inits.push_str(&format!(", f{k} = \"\""));
        ctors.push_str(&format!("    | Edit{k} String\n    | Save{k}\n"));
        arms.push_str(&format!(
            "        Edit{k} s ->\n            ( {{ model | f{k} = s }}, Cmd.none )\n\n\
             \x20       Save{k} ->\n            ( {{ model | base = System.getenvOr \"SKY_WIRE_GROWTH_UNSET_\" (\"{k}\" ++ stamp model) }}, Cmd.none )\n\n"
        ));
        buttons.push(format!(
            "Ui.button [] {{ onPress = Just Save{k}, label = Ui.text model.f{k} }}"
        ));
    }
    fields.push_str("    }\n");
    format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.System as System\n\
         import Sky.Core.String as String\n\
         import Sky.Core.List as List\n\
         import Std.Spa as Spa\n\
         import Std.Cmd as Cmd\n\
         import Std.Sub as Sub\n\
         import Std.Ui as Ui\n\
         import Std.Html exposing (Html)\n\n\n\
         type alias Model =\n{fields}\n\n\
         type Msg\n{ctors}\n\n\
         init : () -> ( Model, Cmd Msg )\n\
         init _ =\n    ( {{ {inits} }}, Cmd.none )\n\n\n\
         stamp : Model -> String\n\
         stamp m =\n    String.fromInt (List.length [ m ])\n\n\n\
         update : Msg -> Model -> ( Model, Cmd Msg )\n\
         update msg model =\n    case msg of\n{arms}\n\
         view : Model -> Html Msg\n\
         view model =\n    Ui.layout [] (Ui.column [] [ {buttons} ])\n\n\n\
         subscriptions : Model -> Sub Msg\n\
         subscriptions _ =\n    Sub.none\n\n\n\
         main : Task Error ()\n\
         main =\n    Spa.app (Spa.config {{ init = init, update = update, view = view, subscriptions = subscriptions }})\n",
        buttons = buttons.join(", ")
    )
}

/// Build speed (growth guard): the generated wire must grow LINEARLY with the
/// app. Each `SaveK` branch reads the whole model, so when every
/// whole-model branch carried its own copy of the Model's field list, `Shared`
/// grew with branches × fields — doubling the app roughly quadrupled it (N=50
/// to 100: 13.6k to 47k lines on the grill app). The bound below allows the
/// linear per-branch alias lines and fails on any per-branch field list.
/// Falsifier: render each whole-model record in full again (no `WireShapes`
/// dedupe in `gen_shared`) and the N=100 ratio exceeds the bound.
#[test]
fn generated_wire_grows_linearly_with_whole_model_branches() {
    let mut shared_lines = Vec::new();
    for n in [25usize, 50, 100] {
        let proj = scratch_std_app("spa-wire-growth", &scaled_whole_model_app(n));
        let status = Command::new(SKY)
            .args(["spa-split", "src/Main.sky", "--out", ".split"])
            .current_dir(&proj)
            .status()
            .expect("run sky spa-split");
        assert!(status.success(), "sky spa-split should succeed at N={n}");
        let user = std::fs::read_to_string(proj.join("src/Main.sky")).unwrap();
        let shared = std::fs::read_to_string(proj.join(".split/shared/Shared.sky")).unwrap();
        let _ = std::fs::remove_dir_all(&proj);
        let (u, s) = (user.lines().count(), shared.lines().count());
        // One field list for the Model, whatever the branch count.
        assert_eq!(
            codec_chains_with_fields(&shared, &["base", "f1", &format!("f{n}")]),
            1,
            "N={n}: the Model's fields must be declared once:\n{shared}"
        );
        shared_lines.push((n, u, s));
    }
    for (n, u, s) in &shared_lines {
        assert!(
            *s <= 4 * *u,
            "N={n}: generated Shared has {s} lines for {u} user lines; the wire must \
             stay linear in the app (all: {shared_lines:?})"
        );
    }
    for w in shared_lines.windows(2) {
        let ((n0, _, s0), (n1, _, s1)) = (w[0], w[1]);
        assert!(
            (s1 as f64) < 2.3 * (s0 as f64),
            "Shared grew from {s0} lines (N={n0}) to {s1} (N={n1}): more than linear"
        );
    }
}

/// `sky spa-split` on a `Std.App` entry (`main = App.run app`) splits the
/// `Spa.app` entry synthesised from the `App` value, as `sky build --target
/// web:app` does, so both generated projects compile. It used to split the raw
/// entry, which imports `Std.App` and not `Std.Spa`: the generated code named
/// `Spa.reportRpcFailure` and the other `Spa.*` helpers without importing them,
/// and `sky spa-split --build` failed with [E1001] in code the user never wrote.
#[test]
fn a_std_app_entry_splits_into_projects_that_compile() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/app-console-auth/src/Main.sky");
    let proj = scratch_std_app(
        "spa-split-std-app",
        &std::fs::read_to_string(fixture).unwrap(),
    );
    let out = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out", ".split"])
        .current_dir(&proj)
        .output()
        .expect("run sky spa-split");
    assert!(
        out.status.success(),
        "sky spa-split should succeed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for leg in ["backend", "frontend"] {
        if let Err(e) = project::emit_example_source(&repo_root(), &proj.join(".split").join(leg)) {
            panic!("the split's {leg} must compile:\n{e}");
        }
    }
    // The synthesised entry is staged beside the build's own, never in `src/`.
    let src = std::fs::read_to_string(proj.join("src/Main.sky")).unwrap();
    assert!(
        !src.contains("Spa.app"),
        "the user's entry must not be rewritten"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A whole-model server branch whose Model holds an ENUM (a union of nullary
/// constructors) with no `Codec` crosses the wire: the split writes the
/// enum's `Codec.enum` itself, each constructor named by its own name. Before
/// v0.33.0 it was refused with a hint to write that codec by hand, so
/// `examples/77-demo-expenses` (a server arm reading `model.category`) did not
/// build for `web:app`, although the same enum inside a record crossed.
#[test]
fn a_bare_enum_wire_field_gets_a_generated_enum_codec() {
    let src = "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\
         import Sky.Core.File as File\n\
         import Sky.Core.List as List\n\
         import Sky.Core.String as String\n\
         import Std.Spa as Spa\n\
         import Std.Cmd as Cmd\n\
         import Std.Sub as Sub\n\
         import Std.Ui as Ui\n\
         import Std.Html exposing (Html)\n\n\n\
         type Page\n    = Home\n    | Settings\n\n\n\
         type alias Model =\n    { page : Page, saved : Int }\n\n\n\
         type Msg\n    = Save\n\n\n\
         init : () -> ( Model, Cmd Msg )\n\
         init _ =\n    ( { page = Home, saved = 0 }, Cmd.none )\n\n\n\
         stamp : Model -> String\n\
         stamp m =\n    String.fromInt (List.length [ m ])\n\n\n\
         update : Msg -> Model -> ( Model, Cmd Msg )\n\
         update msg model =\n    case msg of\n        Save ->\n            let\n                _ =\n                    Task.run (File.writeFile \"saved.txt\" (stamp model))\n            in\n            ( { model | saved = model.saved + 1 }, Cmd.none )\n\n\n\
         view : Model -> Html Msg\n\
         view model =\n    Ui.layout [] (Ui.text (String.fromInt model.saved))\n\n\n\
         subscriptions : Model -> Sub Msg\n\
         subscriptions _ =\n    Sub.none\n\n\n\
         main : Task Error ()\n\
         main =\n    Spa.app (Spa.config { init = init, update = update, view = view, subscriptions = subscriptions })\n";
    let proj = scratch_std_app("spa-enum-wire", src);
    let out = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out", ".split"])
        .current_dir(&proj)
        .output()
        .expect("run sky spa-split");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "a bare enum on the wire must get a generated Codec.enum, not a refusal:\n{err}"
    );
    let sources = split_sources(&proj.join(".split"));
    assert!(
        sources.values().any(
            |s| s.contains("SpaCodec_.enum [ ( Home, \"Home\" ), ( Settings, \"Settings\" ) ]")
        ),
        "the generated wire module must carry the enum codec with every constructor"
    );
    for leg in ["backend", "frontend"] {
        if let Err(e) = project::emit_example_source(&repo_root(), &proj.join(".split").join(leg)) {
            let _ = std::fs::remove_dir_all(&proj);
            panic!("the split's {leg} must compile:\n{e}");
        }
    }
    let _ = std::fs::remove_dir_all(&proj);
}

/// `examples/77-demo-expenses` builds for `--target web:app`, as its docs say.
/// It failed on three split defects, each fixed in v0.33.0:
///   1. the server arm `Submit` reads `model.category`, an enum with no
///      `Codec`: refused (now a generated `Codec.enum`, see
///      `a_bare_enum_wire_field_gets_a_generated_enum_codec`);
///   2. the follow-up `Changed` carries `List Expense`, and the project's own
///      `Expense.codec` was not matched, because the solver expands the record
///      alias in `Codec Expense` but leaves the wire field nominal: the split
///      fell back to `Codec.auto`, which has no blank for the `Money` field;
///   3. the app publishes (push mode), and a push-mode backend left out the
///      client-result branches (`Decide`, `Changed`): the handler answered
///      `{}` for a `{ result }` response, so the backend did not build, and the
///      branch's `Cmd.perform` task would not have run.
#[test]
fn demo_expenses_builds_for_web_app() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&repo_root().join("examples/77-demo-expenses"), &proj);
    let out = Command::new(SKY)
        .args(["check", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky check");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let split = proj.join(".skyapp/check-web-app/.split/backend/src");
    let shared = std::fs::read_to_string(split.join("Shared.sky")).unwrap_or_default();
    let backend = std::fs::read_to_string(split.join("Main.sky")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        out.status.success(),
        "77-demo-expenses must build for web:app:\n{log}"
    );
    assert!(
        shared.contains("SpaCodec_.enum [ ( SpaTy_Expense_.Travel, \"Travel\" )"),
        "the enum field `category` gets a generated Codec.enum"
    );
    assert!(
        shared.contains("(SpaCodec_.list SpaTy_Expense_.codec)"),
        "a `List Expense` wire field uses the project's own `Expense.codec`"
    );
    let decide = backend
        .split("\ndecideHandler req =")
        .nth(1)
        .and_then(|rest| rest.split("\n\n\n").next())
        .unwrap_or("");
    assert!(
        decide.contains("spaRunPerform_ cmd") && decide.contains("{ result = result }"),
        "the push-mode client-result handler runs the task and answers its result:\n{decide}"
    );
}

/// A push-mode app (one arm publishes, the app subscribes) settles a
/// server-internal chain inside the RPC, as an app without push does, and
/// hands what the settled chain left to the broker. Before v0.33.0 push mode
/// left chaining out: `Ship`'s handler never ran its `Cmd.perform` (the broker
/// ignores a perform), so the server-internal `Shipped` never ran and its
/// write (`note`) was lost with no error.
#[test]
fn a_push_mode_chain_settles_and_publishes_its_residual() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-server-chain"),
        &proj,
    );
    let main = proj.join("src/Main.sky");
    let src = std::fs::read_to_string(&main).unwrap();
    let src = src
        .replace(
            "( { model | count = model.count + 1 }, Cmd.none )",
            "( { model | count = model.count + 1 }, Cmd.publish \"notes\" \"bump\" )",
        )
        .replace(
            "subscriptions _ =\n    Sub.none",
            "subscriptions _ =\n    Sub.subscribeTopic \"notes\" (\\_ -> Bump)",
        );
    assert!(
        src.contains("Cmd.publish \"notes\" \"bump\"") && src.contains("Sub.subscribeTopic"),
        "the fixture edit must apply"
    );
    std::fs::write(&main, src).unwrap();
    let out = Command::new(SKY)
        .args(["spa-split", "src/Main.sky", "--out", ".split"])
        .current_dir(&proj)
        .output()
        .expect("run sky spa-split");
    let backend =
        std::fs::read_to_string(proj.join(".split/backend/src/Main.sky")).unwrap_or_default();
    let ship = backend
        .split("\nshipHandler req =")
        .nth(1)
        .and_then(|rest| rest.split("\n\n\n").next())
        .unwrap_or("")
        .to_string();
    let built = if out.status.success() {
        ["backend", "frontend"]
            .iter()
            .map(|leg| project::emit_example_source(&repo_root(), &proj.join(".split").join(leg)))
            .collect::<Result<Vec<_>, _>>()
            .map(|_| ())
    } else {
        Ok(())
    };
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        out.status.success(),
        "spa-split must succeed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    if let Err(e) = built {
        panic!("the split must compile:\n{e}");
    }
    assert!(
        ship.contains("spaChainSettle_ m2 cmd update"),
        "the push-mode `Ship` handler must settle its chain:\n{ship}"
    );
    assert!(
        ship.contains("spaInterpretPublish spaBroker cmdPush_"),
        "it publishes the settled chain's residual (the continuation's publish):\n{ship}"
    );
    assert!(
        ship.contains("mFinal.note"),
        "it answers the continuation's write from the settled model:\n{ship}"
    );
}

// ── The front end runs once per Sky.Spa build ────────────────────────────────

/// The `note: front end: …` line of the PARENT's `SKY_TIMINGS` table (the one
/// headed `sky <verb> in <dir>/`; each split leg prints its own table under
/// its own directory).
fn parent_front_end_note(stderr: &str, verb: &str, dir: &std::path::Path) -> String {
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let header = format!("sky timings (sky {verb} in {name}/):");
    let at = stderr
        .rfind(&header)
        .unwrap_or_else(|| panic!("no `{header}` table in:\n{stderr}"));
    stderr[at..]
        .lines()
        .take_while(|l| !l.trim().is_empty())
        .find_map(|l| l.trim().strip_prefix("note: front end: "))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("no front-end note in the parent table:\n{}", &stderr[at..]))
}

/// Every generated source file (`.sky` + `sky.toml`) of a split, by path
/// relative to the split dir. Build outputs (`sky-out`, `dist`) are left out.
fn split_sources(dir: &std::path::Path) -> std::collections::BTreeMap<String, String> {
    fn walk(
        root: &std::path::Path,
        d: &std::path::Path,
        out: &mut std::collections::BTreeMap<String, String>,
    ) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            if p.is_dir() {
                if !matches!(
                    n.as_str(),
                    "sky-out" | "dist" | ".skycache" | "node_modules"
                ) {
                    walk(root, &p, out);
                }
            } else if n.ends_with(".sky") || n == "sky.toml" {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string();
                out.insert(rel, std::fs::read_to_string(&p).unwrap());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// `sky build` on a direct `Spa.app` entry checks the app's own source first
/// (its front half: parse, types, lowering) and then splits it. The split
/// used to load the sources into a second db and type-check the whole
/// program again (twice, when a continuation stays on the server), so the
/// parent ran the front end two or three times for one program. It now
/// analyses the db the front half loaded: one load, one check. `sky check`
/// takes the same path as `sky build` (check == build), so it also loads and
/// checks the parent once. The split the build writes is byte-identical to the
/// one a fresh `sky spa-split` writes.
#[test]
fn a_direct_spa_build_runs_the_front_end_once() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(fixture_entry().parent().unwrap().parent().unwrap(), &proj);

    let check = Command::new(SKY)
        .args(["check", "src/Main.sky"])
        .current_dir(&proj)
        .env("SKY_TIMINGS", "1")
        .output()
        .expect("run sky check");
    let check_err = String::from_utf8_lossy(&check.stderr).to_string();
    assert!(check.status.success(), "sky check failed:\n{check_err}");
    assert_eq!(
        parent_front_end_note(&check_err, "check", &proj),
        "1 source load(s), 1 type check(s)",
        "`sky check` on a Spa entry takes the build path: one front half, \
         reused by the split analysis"
    );

    let build = Command::new(SKY)
        .args(["build", "src/Main.sky"])
        .current_dir(&proj)
        .env("SKY_TIMINGS", "1")
        .output()
        .expect("run sky build");
    let build_err = String::from_utf8_lossy(&build.stderr).to_string();
    assert!(
        build.status.success(),
        "sky build failed:\n{}{build_err}",
        String::from_utf8_lossy(&build.stdout)
    );
    assert_eq!(
        parent_front_end_note(&build_err, "build", &proj),
        "1 source load(s), 1 type check(s)",
        "the split must analyse the db the front half loaded"
    );

    // The reused db writes exactly the split a fresh load writes.
    let fresh = scratch();
    let _ = std::fs::remove_dir_all(&fresh);
    let split = Command::new(SKY)
        .args([
            "spa-split",
            "src/Main.sky",
            "--out",
            fresh.to_str().unwrap(),
        ])
        .current_dir(&proj)
        .output()
        .expect("run sky spa-split");
    assert!(split.status.success(), "sky spa-split failed");
    let built = split_sources(&proj.join(".split"));
    let generated = split_sources(&fresh);
    assert!(!built.is_empty(), "the build wrote no split");
    assert_eq!(
        built.keys().collect::<Vec<_>>(),
        generated.keys().collect::<Vec<_>>(),
        "same files"
    );
    for (rel, text) in &built {
        assert_eq!(text, &generated[rel], "{rel} differs from a fresh split");
    }
    let _ = std::fs::remove_dir_all(&fresh);
    let _ = std::fs::remove_dir_all(&proj);
}

// ── `init`'s command reaches server-only bindings ───────────────────────────
//
// Regression (v0.27.9, found building a database-backed app with
// `--target web:app`): `update` arms that return `Cmd.perform <server task>
// ToMsg` were rewritten into an RPC, but `init` was copied into the wasm client
// verbatim, so its `Cmd.perform loadTickets Loaded` named a binding the
// frontend excludes and the client failed with `Undefined name: loadTickets`
// (reported by Sky as a split defect). The split now sends one RPC from the
// client `init` (`POST /_rpc/SpaInit_`); the backend runs `init ()`'s command
// and answers the follow-up Msgs, which the client dispatches through `update`.

/// The server module both fixtures use: two tasks that touch the file system.
const INIT_RPC_BOOT_SKY: &str = r#"module Boot exposing (status, note)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)
import Sky.Core.Task as Task
import Sky.Core.File as File


status : Task Error String
status =
    File.writeFile "status.txt" "ready"
        |> Task.andThen (\_ -> File.readFile "status.txt")


note : Task Error String
note =
    File.readFile "note.txt"
        |> Task.onError (\_ -> Task.succeed "no note")
"#;

/// Every shape that reaches `init`'s command: a direct `Cmd.perform` of an
/// entry binding, a qualified binding of another module through a helper
/// command, a `let`-bound command, all inside one `Cmd.batch`.
const INIT_RPC_ENTRY_MAIN_SKY: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error as Error exposing (Error)
import Sky.Core.Task as Task
import Sky.Core.File as File
import Std.App as App
import Std.Sub as Sub
import Std.Cmd as Cmd
import Std.Ui as Ui exposing (Element)
import Boot


type alias Model =
    { items : String, status : String, note : String }


type Msg
    = Loaded (Result Error String)
    | StatusRead (Result Error String)
    | Noted (Result Error String)
    | Refresh


loadItems : Task Error String
loadItems =
    File.writeFile "seed.txt" "apples"
        |> Task.andThen (\_ -> File.readFile "seed.txt")


refreshCmd : Cmd Msg
refreshCmd =
    Cmd.perform Boot.status StatusRead


init : () -> ( Model, Cmd Msg )
init _ =
    let
        noteCmd =
            Cmd.perform Boot.note Noted
    in
    ( { items = "", status = "", note = "" }
    , Cmd.batch [ Cmd.perform loadItems Loaded, refreshCmd, noteCmd ]
    )


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        Loaded r ->
            ( { model | items = Result.withDefault "?" r }, Cmd.none )

        StatusRead r ->
            ( { model | status = Result.withDefault "?" r }, Cmd.none )

        Noted r ->
            ( { model | note = Result.withDefault "?" r }, Cmd.none )

        Refresh ->
            ( model, refreshCmd )


view : Model -> Element Msg
view model =
    Ui.text (model.items ++ " " ++ model.status ++ " " ++ model.note)


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = subscriptions
        }
        |> App.withNotFound ()


main =
    App.run app
"#;

/// `init` in a sibling module (`State`), the Msg union in another (`Types`).
const INIT_RPC_TYPES_SKY: &str = r#"module Types exposing (Model, Msg(..))

import Sky.Core.Prelude exposing (..)
import Sky.Core.Error exposing (Error)


type alias Model =
    { status : String, note : String }


type Msg
    = StatusRead (Result Error String)
    | Noted (Result Error String)
"#;

const INIT_RPC_STATE_SKY: &str = r#"module State exposing (init)

import Sky.Core.Prelude exposing (..)
import Std.Cmd as Cmd
import Types exposing (Model, Msg(..))
import Boot


init : () -> ( Model, Cmd Msg )
init _ =
    ( { status = "", note = "" }
    , Cmd.batch [ Cmd.perform Boot.status StatusRead, Cmd.perform Boot.note Noted ]
    )
"#;

const INIT_RPC_SIBLING_MAIN_SKY: &str = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Std.App as App
import Std.Sub as Sub
import Std.Cmd as Cmd
import Std.Ui as Ui exposing (Element)
import Types exposing (Model, Msg(..))
import State exposing (init)


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        StatusRead r ->
            ( { model | status = Result.withDefault "?" r }, Cmd.none )

        Noted r ->
            ( { model | note = Result.withDefault "?" r }, Cmd.none )


view : Model -> Element Msg
view model =
    Ui.text (model.status ++ " " ++ model.note)


subscriptions : Model -> Sub Msg
subscriptions _ =
    Sub.none


app =
    App.app
        { init = init
        , update = update
        , view = view
        , subscriptions = subscriptions
        }
        |> App.withNotFound ()


main =
    App.run app
"#;

/// Build `proj` with `--target web:app`, assert the client never names a
/// server-only binding and `init` sends the RPC, then (Go-gated) run the
/// backend and check `POST /_rpc/SpaInit_` answers every follow-up Msg.
#[cfg(unix)]
fn assert_init_rpc_split(
    proj: &std::path::Path,
    init_rel: &str,
    banned: &[&str],
    follows: &[&str],
) {
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let split = proj.join(".skyapp/web-app/.split");
    let front_init = std::fs::read_to_string(split.join("frontend/src").join(init_rel))
        .unwrap_or_else(|e| panic!("frontend copy of {init_rel} must exist ({e}):\n{log}"));
    for b in banned {
        assert!(
            !front_init.contains(b),
            "the client `init` must not name the server-only `{b}`:\n{front_init}\n{log}"
        );
    }
    assert!(
        front_init.contains("\"/_rpc/SpaInit_\""),
        "the client `init` must send the init RPC:\n{front_init}"
    );
    let back = std::fs::read_to_string(split.join("backend/src/Main.sky")).unwrap();
    assert!(
        back.contains("SpaServer_.rpc \"POST /_rpc/SpaInit_\""),
        "the backend must serve the init RPC:\n{back}"
    );
    if !required(Need::Go, have_go()) {
        return;
    }
    assert!(
        output.status.success(),
        "--target web:app must build when init's command reaches the server:\n{log}"
    );
    let backend_dir = split.join("backend");
    let port = free_port();
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let child = ChildGroup::spawn(
        Command::new(backend_dir.join("sky-out/app"))
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the split backend");
    assert!(
        wait_for_spa_backend(&log_path, 80),
        "the split backend never listened:\n{}",
        std::fs::read_to_string(&log_path).unwrap_or_default()
    );
    let (code, body) = curl_post_status_body(port, "/_rpc/SpaInit_", "\"\"")
        .expect("POST /_rpc/SpaInit_ should answer");
    drop(child);
    assert_eq!(code, 200, "the init RPC must answer 200: {body}");
    for f in follows {
        assert!(
            body.contains(f),
            "the init RPC must answer the follow-up `{f}`: {body}"
        );
    }
}

#[test]
fn init_command_reaching_server_bindings_runs_through_an_init_rpc() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app("init-rpc-entry", INIT_RPC_ENTRY_MAIN_SKY);
    std::fs::write(proj.join("src/Boot.sky"), INIT_RPC_BOOT_SKY).unwrap();
    assert_init_rpc_split(
        &proj,
        "Main.sky",
        &["loadItems", "Boot.status", "Boot.note"],
        &[
            "Loaded",
            "apples",
            "StatusRead",
            "ready",
            "Noted",
            "no note",
        ],
    );
    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn init_in_a_sibling_module_reaching_server_bindings_runs_through_an_init_rpc() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch_std_app("init-rpc-sibling", INIT_RPC_SIBLING_MAIN_SKY);
    std::fs::write(proj.join("src/Boot.sky"), INIT_RPC_BOOT_SKY).unwrap();
    std::fs::write(proj.join("src/Types.sky"), INIT_RPC_TYPES_SKY).unwrap();
    std::fs::write(proj.join("src/State.sky"), INIT_RPC_STATE_SKY).unwrap();
    assert_init_rpc_split(
        &proj,
        "State.sky",
        &["Boot.status", "Boot.note"],
        &["StatusRead", "ready", "Noted", "no note"],
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// Configuration is code (v0.27.9): the split backend honours the app's
/// `App.withConfig (WebConfig { store = … })` and `App.withBase`, as the
/// Sky.Live build does (operator env > code > default). Before, the App→Spa
/// synthesis dropped both builders, so the backend took its session store only
/// from `sky.toml` `[live]` or the environment: this app's code-named store
/// was never seen and the boot line named no store at all.
#[test]
#[cfg(unix)]
fn a_spa_backend_honours_the_store_the_app_names_with_with_config() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build(
        "spa-deeplink",
        &[(
            "src/Main.sky",
            "        |> App.withNotFound NotFoundPage\n",
            "        |> App.withNotFound NotFoundPage\n        |> App.withConfig (App.WebConfig { App.webDefaults | store = Just \"postgres\" })\n        |> App.withBase { App.baseDefaults | logLevel = Config.Debug }\n",
        ), (
            "src/Main.sky",
            "import Std.App as App\n",
            "import Std.App as App\nimport Sky.Config as Config\n",
        )],
    );
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    assert!(
        !log.contains("withConfig") || !log.contains("NOT carried"),
        "withConfig must be carried, not dropped:\n{log}"
    );
    let dir = proj.join(".skyapp/web-app/.split/backend");
    let backend = std::fs::read_to_string(dir.join("src/Main.sky")).unwrap_or_default();
    assert!(
        backend.contains("spaServerConfig_"),
        "the backend applies the app's code configuration at boot:\n{backend}"
    );
    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .unwrap_or_default();
    assert!(
        !front.contains("spaServerConfig_"),
        "the server configuration never reaches the wasm client:\n{front}"
    );
    let port = free_port();
    let stdout = dir.join("server.log");
    let stderr = dir.join("server.err");
    let _child = ChildGroup::spawn(
        Command::new(dir.join("sky-out/app"))
            .current_dir(&dir)
            .env("PORT", port.to_string())
            .env("SKY_CONSOLE_AUTH", "off")
            .env_remove("ENV")
            .env_remove("SKY_LIVE_STORE")
            .env_remove("SKY_LIVE_STORE_PATH")
            .env_remove("SKY_LOG_LEVEL")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap()),
    )
    .expect("start the split backend");
    assert!(
        wait_for_spa_backend(&stdout, 120),
        "the split backend did not start:\n{}\n{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    let both = format!(
        "{}{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    assert!(
        both.contains("The session store \"postgres\", set by App.withConfig"),
        "the backend resolves the store the code names, and says who named it:\n{both}"
    );
    // The operator's variable still wins over the code.
    drop(_child);
    let port = free_port();
    let _child = ChildGroup::spawn(
        Command::new(dir.join("sky-out/app"))
            .current_dir(&dir)
            .env("PORT", port.to_string())
            .env("SKY_CONSOLE_AUTH", "off")
            .env_remove("ENV")
            .env("SKY_LIVE_STORE", "memory")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap()),
    )
    .expect("start the split backend");
    assert!(wait_for_spa_backend(&stdout, 120), "restart failed");
    let both = format!(
        "{}{}",
        std::fs::read_to_string(&stdout).unwrap_or_default(),
        std::fs::read_to_string(&stderr).unwrap_or_default()
    );
    assert!(
        both.contains("The session store \"memory\", set by SKY_LIVE_STORE in the environment"),
        "the operator's variable wins over the code:\n{both}"
    );
}

/// A `--target web:app` backend run as a deploy runs it: the binary and its
/// `sky.toml` in `<root>/backend` (the working directory), the client in
/// `<root>/frontend/dist`, and NOT the build's `backend/<static>` copy. The
/// app's `App.withConfig` names a port, `static` and `staticUrl`. The backend
/// listens on the operator's `PORT`, never the code's port; `/brand/<file>`
/// serves the committed file (from `dist/brand`, the deploy's only copy); the
/// page and the wasm serve; and the build's precompress manifest does not.
#[test]
fn a_spa_backend_with_code_static_config_serves_in_the_deploy_layout() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-deeplink"),
        &proj,
    );
    let logo = "<svg xmlns=\"http://www.w3.org/2000/svg\"><title>brand-logo</title></svg>";
    std::fs::create_dir_all(proj.join("brand")).unwrap();
    std::fs::write(proj.join("brand/logo.svg"), logo).unwrap();
    // The test HOLDS the code's port until the end, so nothing else can bind
    // it. It used to pick a free port and later assert that nothing listened
    // there, and another process on the runner took the port in between
    // (release run 52134641307, gate-core-sky 1: "the code's `port` must not
    // be bound" with the backend on PORT). A backend that tried the code's
    // port now cannot bind it and does not start.
    let code_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let code_port = code_listener.local_addr().unwrap().port();
    let main = proj.join("src/Main.sky");
    let src = std::fs::read_to_string(&main).unwrap();
    let from = "        |> App.withNotFound NotFoundPage\n";
    assert_eq!(src.matches(from).count(), 1);
    std::fs::write(
        &main,
        src.replacen(
            from,
            &format!(
                "{from}        |> App.withConfig (App.WebConfig {{ App.webDefaults | port = {code_port}, inputMode = Just \"debounce\", static = Just \"brand\", staticUrl = Just \"/brand\" }})\n"
            ),
            1,
        ),
    )
    .unwrap();
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let split = proj.join(".skyapp/web-app/.split");
    let dist = split.join("frontend/dist");
    assert!(
        dist.join("brand/logo.svg").is_file(),
        "the build copies the static dir into dist"
    );
    // The deploy layout.
    let root = proj.join("deploy-root");
    std::fs::create_dir_all(root.join("backend")).unwrap();
    std::fs::copy(split.join("backend/sky-out/app"), root.join("backend/app")).unwrap();
    std::fs::copy(
        split.join("backend/sky.toml"),
        root.join("backend/sky.toml"),
    )
    .unwrap();
    copy_tree(&dist, &root.join("frontend/dist"));
    assert!(!root.join("backend/brand").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            root.join("backend/app"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let wasm = std::fs::read_dir(&dist)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .find(|n| n.starts_with("main.") && n.ends_with(".wasm"))
        .expect("a hashed wasm in dist");
    let port = free_port();
    let stdout = root.join("server.log");
    let stderr = root.join("server.err");
    let child = ChildGroup::spawn(
        Command::new(root.join("backend/app"))
            .current_dir(root.join("backend"))
            .env("PORT", port.to_string())
            .env("SKY_CONSOLE_AUTH", "off")
            .env_remove("ENV")
            .env_remove("SKY_LIVE_PORT")
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap()),
    )
    .expect("start the split backend");
    let up = wait_for_spa_backend(&stdout, 120);
    let logs = || {
        format!(
            "{}{}",
            std::fs::read_to_string(&stdout).unwrap_or_default(),
            std::fs::read_to_string(&stderr).unwrap_or_default()
        )
    };
    assert!(up, "the split backend did not start:\n{}", logs());
    let page = curl_status_ctype(port, "/");
    let brand = curl_status_ctype(port, "/brand/logo.svg");
    let brand_body = curl_body_p(port, "/brand/logo.svg");
    let wasm_st = curl_status_ctype(port, &format!("/{wasm}"));
    let manifest = curl_body_p(port, "/sky-precompress.json");
    let all = logs();
    drop(child);
    drop(code_listener);
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        all.contains(&format!(":{port}")),
        "the backend listens on the operator's PORT:\n{all}"
    );
    assert!(
        !all.contains(&format!(":{code_port}")),
        "the code's `port` must not be used when PORT is set (the test holds it, so a backend that tried it could not start):\n{all}"
    );
    let (code, ctype) = page.expect("GET /");
    assert!(
        code == 200 && ctype.starts_with("text/html"),
        "GET /: {code} {ctype}"
    );
    let (code, ctype) = brand.expect("GET /brand/logo.svg");
    assert!(
        code == 200 && ctype.starts_with("image/svg+xml"),
        "GET /brand/logo.svg: {code} {ctype}"
    );
    assert_eq!(
        brand_body.as_deref(),
        Some(logo),
        "the committed brand file"
    );
    let (code, ctype) = wasm_st.expect("GET the wasm");
    assert!(
        code == 200 && ctype == "application/wasm",
        "GET /{wasm}: {code} {ctype}"
    );
    assert!(
        !manifest.unwrap_or_default().contains("sha256"),
        "the build's precompress manifest is not served"
    );
}

fn readset_noneleaf_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-readset-noneleaf")
}

/// The field names in the field lines [`wire_record_fields`] returns
/// (`{ a : T`, `, b : U`).
fn wire_fields(lines: &str) -> Vec<String> {
    lines
        .lines()
        .filter_map(|l| {
            let l = l.trim().trim_start_matches(['{', ',']).trim();
            l.split_once(" :").map(|(n, _)| n.trim().to_string())
        })
        .filter(|n| !n.is_empty())
        .collect()
}

/// The generated client arm `<ctor> ->` of the frontend `update`, up to the
/// next arm at the same indentation.
fn frontend_arm<'a>(front: &'a str, ctor: &str) -> &'a str {
    let head = format!("\n        {ctor} ->\n");
    let Some(start) = front.find(&head) else {
        return "";
    };
    let rest = &front[start + 1..];
    let mut end = rest.len();
    for (i, _) in rest.match_indices("\n        ") {
        let after = &rest[i + 9..];
        if i > 0 && after.starts_with(|c: char| c.is_ascii_uppercase()) {
            end = i;
            break;
        }
    }
    &rest[..end]
}

/// Sky.Spa soundness: a model field read through a MODEL-DERIVED local must
/// ride the RPC request, and a client-result root's `Cmd.none` leaf must send no
/// RPC and must never dispatch `Got (Err …)`.
///
/// Generation leg (always runs): each derived-read arm's `<Msg>Req` carries the
/// field its branch reads (before the fix the read through `m2` was dropped and
/// the request was `{}`), the `Gated` / `ByMode` client arms keep `Cmd.none` on
/// the none leaf and send the RPC only on the perform leaf, and the client-result
/// response says "no task ran" as an empty `result` list.
#[test]
fn readset_through_derived_locals_and_none_leaf_sends_no_rpc() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);
    let entry = readset_noneleaf_fixture_dir().join("src/Main.sky");
    let o = Command::new(SKY)
        .args([
            "spa-split",
            entry.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    assert!(
        o.status.success(),
        "sky spa-split should succeed:\n{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let shared = std::fs::read_to_string(out.join("shared/Shared.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let _ = std::fs::remove_dir_all(&out);

    for (req, field) in [
        ("AliasCondReq", "flag"),
        ("AliasReadReq", "mode"),
        ("StampedReq", "flag"),
        ("DestructuredReq", "flag"),
        ("CaseOfReq", "flag"),
    ] {
        // One wire record per shape: `req` may be a one-line alias of the
        // record that owns its shape, or embed the whole model.
        let block = wire_record_fields(&shared, req);
        assert!(
            wire_fields(&block).iter().any(|f| f == field),
            "{req} must carry `{field}`: the branch reads it through a model-derived \
             local, and without it the backend rebuilds it from `init ()`:\n{block}"
        );
    }

    // The none leaf keeps `Cmd.none` in the client and sends no request.
    for ctor in ["Gated", "ByMode"] {
        let arm = frontend_arm(&front, ctor);
        assert!(!arm.is_empty(), "client arm `{ctor}` missing:\n{front}");
        assert!(
            arm.contains("Cmd.none") && arm.contains("spaRpc_"),
            "client arm `{ctor}` must keep its `Cmd.none` leaf and send the RPC \
             only on the perform leaf:\n{arm}"
        );
    }

    // "No task ran" is its own answer: an empty `result` list, which the
    // client maps to `( model, Cmd.none )`.
    for resp in ["GatedResp", "GuardedResp", "ByModeResp", "CaseOfResp"] {
        let block = wire_record_fields(&shared, resp);
        assert!(
            block.contains("result : List (Result Error String)"),
            "{resp} must answer `result : List (Result Error String)`:\n{block}"
        );
    }
    let applied = frontend_arm(&front, "AppliedGated (Ok resp)");
    assert!(
        applied.contains("case resp.result of") && applied.contains("SpaCmd_.none"),
        "AppliedGated must map an empty result to `( model, Cmd.none )`:\n{applied}"
    );
}

/// The behaviour leg: the split backend takes the branch Sky.Live takes, and a
/// `Cmd.none` leaf answers "no task ran", never `Err`. Each request is the one
/// the generated client builds: the fields of the generated `<Msg>Req`, taken
/// from the client model.
#[test]
#[cfg(unix)]
fn readset_noneleaf_backend_takes_the_live_branch_and_sends_no_false_err() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&readset_noneleaf_fixture_dir(), &proj);
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "web:app build failed:\n{log}");
    let shared = std::fs::read_to_string(proj.join(".split/shared/Shared.sky"))
        .expect("generated shared module");
    let backend_dir = proj.join(".split/backend");
    // The wire hash the generated client sends (`X-Sky-Wire`). Without it the
    // backend treats the request as a pre-v0.27.0 client's and settles the
    // follow-ups itself, which would hide the branch it took.
    let backend_src = std::fs::read_to_string(backend_dir.join("src/Main.sky"))
        .expect("generated backend module");
    let wire = backend_src
        .split_once("spaSetWireHash_ \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(h, _)| h.to_string())
        .expect("the backend sets its wire hash");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(app_bin.is_file(), "backend binary must be built:\n{log}");
    std::fs::create_dir_all(backend_dir.join("data")).unwrap();

    let port = free_port();
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .env("SKY_CONSOLE_AUTH", "off")
            .env_remove("SPA_NONELEAF_P")
            .stdin(std::process::Stdio::null())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the split backend");
    if !wait_for_spa_backend(&log_path, 120) {
        let _ = child.kill();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("the split backend never reported listening on :{port}");
    }

    // The client model a request is built from, as JSON values per field. The
    // page sets `flag`, `mode` and `log` with its own controls; `n` is only
    // ever written by the server, so a page holds `init`'s value until a
    // server answer tags a new one (§30).
    let model = |flag: bool, mode: Option<&str>| -> Vec<(&'static str, String)> {
        vec![
            ("n", "0".to_string()),
            ("flag", flag.to_string()),
            (
                "mode",
                mode.map(|m| format!("\"{m}\"")).unwrap_or("null".into()),
            ),
            ("log", "\"L\"".to_string()),
        ]
    };
    let post = |ctor: &str, m: &[(&'static str, String)]| -> String {
        let fields = wire_fields(&wire_record_fields(&shared, &format!("{ctor}Req")));
        let body = fields
            .iter()
            .map(|f| {
                let v = m
                    .iter()
                    .find(|(n, _)| n == f)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| panic!("{ctor}Req field `{f}` is not a model field"));
                format!("\"{f}\":{v}")
            })
            .collect::<Vec<_>>()
            .join(",");
        // A fresh page each time: its token, its tags and the wire hash.
        let (mut tab, _) = SpaTab::open(port, "/", &wire);
        let a = tab.rpc(ctor, &format!("{{{body}}}"), &[]);
        assert_eq!(
            a.status, 200,
            "POST /_rpc/{ctor} must answer 200: {}",
            a.body
        );
        a.body
    };

    let mut failures: Vec<String> = Vec::new();
    let mut expect = |what: &str, ok: bool, resp: &str| {
        if !ok {
            failures.push(format!("{what}: {resp}"));
        }
    };
    // Derived reads: with flag = True Sky.Live takes the perform branch, so the
    // response carries the `Got` follow-up. With the dropped read the backend
    // saw `init ()`'s flag = False and answered no follow-up.
    for ctor in ["AliasCond", "Stamped", "Destructured"] {
        let r = post(ctor, &model(true, None));
        expect(
            &format!("{ctor} flag=True runs the perform (Got follow-up)"),
            r.contains("Got"),
            &r,
        );
        let r = post(ctor, &model(false, None));
        expect(
            &format!("{ctor} flag=False runs no perform"),
            !r.contains("Got"),
            &r,
        );
    }
    // `case m2.mode of Just s -> ( { m2 | log = s }, Cmd.none )`: with mode =
    // Just "x" Sky.Live writes log = "x" and performs nothing. The dropped read
    // saw `init ()`'s Nothing and performed.
    let r = post("AliasRead", &model(false, Some("x")));
    expect(
        "AliasRead mode=Just writes the mode, runs no perform",
        r.contains("\"log\":\"x\"") && !r.contains("Got"),
        &r,
    );
    let r = post("AliasRead", &model(false, None));
    expect(
        "AliasRead mode=Nothing runs the perform",
        r.contains("Got"),
        &r,
    );
    // A client-result root through a derived case subject: flag = True runs the
    // task and answers its Ok result.
    let r = post("CaseOf", &model(true, None));
    expect(
        "CaseOf flag=True answers the task result",
        r.contains("[[\"Ok\""),
        &r,
    );
    // A `Cmd.none` leaf answers "no task ran", never an Err the client would
    // dispatch as `Got (Err …)`.
    for (ctor, m) in [
        ("Gated", model(false, None)),
        ("Guarded", model(false, None)),
        ("ByMode", model(false, None)),
        ("CaseOf", model(false, None)),
    ] {
        let r = post(ctor, &m);
        expect(
            &format!("{ctor} none leaf answers an empty result, no Err"),
            r.contains("\"result\":[]") && !r.contains("Err"),
            &r,
        );
    }
    // The guard rejects (flag = False): Sky.Live keeps `log`. The allow path
    // writes `log`, the reject path keeps it, so the request must carry it.
    let r = post("GuardedWrite", &model(false, None));
    expect(
        "GuardedWrite rejected keeps the client's log",
        r.contains("\"log\":\"L\""),
        &r,
    );
    let r = post("Gated", &model(true, None));
    expect(
        "Gated flag=True answers the task result",
        r.contains("[[\"Ok\""),
        &r,
    );
    let r = post("ByMode", &model(false, Some("hi")));
    expect(
        "ByMode mode=Just answers the task result",
        r.contains("[[\"Ok\""),
        &r,
    );

    let _ = child.kill();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(
        failures.is_empty(),
        "the split backend diverged from Sky.Live:\n{}",
        failures.join("\n")
    );
}

fn async_leaves_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-async-leaves")
}

/// Run `sky spa-split <entry> --out <scratch>`: the report (stdout + stderr)
/// and the output directory. Panics when the split fails.
fn spa_split_into(entry: &std::path::Path) -> (String, PathBuf) {
    let out = scratch();
    let _ = std::fs::remove_dir_all(&out);
    let o = Command::new(SKY)
        .args([
            "spa-split",
            entry.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("run sky spa-split");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(o.status.success(), "sky spa-split should succeed:\n{log}");
    (log, out)
}

/// Every generated client arm whose pattern starts with constructor `ctor`.
fn frontend_arms_of(front: &str, ctor: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in front.match_indices("\n        ") {
        let rest = &front[i + 9..];
        let head = rest.lines().next().unwrap_or("");
        if head.starts_with(ctor)
            && (head[ctor.len()..].starts_with(' ') || head[ctor.len()..].is_empty())
            && head.trim_end().ends_with("->")
        {
            let pat = head.trim_end().trim_end_matches("->").trim_end();
            out.push(frontend_arm(front, pat).to_string());
        }
    }
    out
}

/// The RPC function a generated client arm calls (`Spa.rpc` / `Spa.rpcHold`).
fn arm_rpc_kind(arm: &str) -> &'static str {
    if arm.contains("SpaLib_.rpcHold ") {
        "hold"
    } else if arm.contains("SpaLib_.rpc ") {
        "async"
    } else {
        "none"
    }
}

/// Sky.Spa (v0.27.9): a server arm whose model write the client can compute
/// runs ASYNC through `case` / `if` / `let` and helpers, not only as a direct
/// `( model, cmd )` tuple. The client runs the arm as written, with each command
/// half that needs the server replaced by the RPC (bound once, `spaRpc_`), and
/// keeps each `Cmd.none` leaf, so it sends nothing where Sky.Live performs
/// nothing. Every arm that still holds gets a build note naming it.
#[test]
fn async_leaves_run_their_model_write_in_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (log, out) = spa_split_into(&async_leaves_fixture_dir().join("src/Main.sky"));
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let remote = std::fs::read_to_string(out.join("frontend/src/Remote.sky")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&out);

    let mut failures: Vec<String> = Vec::new();
    for ctor in [
        "CaseWrap",
        "IfWrap",
        "Helper id",
        "HelperPipe id",
        "HelperTwice",
        "Nested",
        "Shadow k",
        "ElseIf",
        "Commented",
        "Untainted",
        "KeepOnly",
        "BodyInline",
        "CrossHelper",
        "PolyArm",
        "NoAnno",
        "AliasAnno",
        "MultiAnno",
    ] {
        let arm = frontend_arm(&front, ctor);
        if arm.is_empty() {
            failures.push(format!("client arm `{ctor}` missing"));
            continue;
        }
        if arm_rpc_kind(arm) != "async" || !arm.contains("spaRpc_") {
            failures.push(format!(
                "`{ctor}` must be async with the RPC bound once:\n{arm}"
            ));
        }
        if log.contains(&format!("`{ctor}` holds")) {
            failures.push(format!("`{ctor}` is async but has a hold note"));
        }
    }
    // A `Cmd.none` leaf stays in the client: no request on that branch.
    for ctor in [
        "CaseWrap",
        "IfWrap",
        "Nested",
        "ElseIf",
        "Commented",
        "Untainted",
    ] {
        let arm = frontend_arm(&front, ctor);
        if !arm.contains("Cmd.none") {
            failures.push(format!("`{ctor}` must keep its `Cmd.none` leaf:\n{arm}"));
        }
    }
    // The model writes stay as written.
    let ifwrap = frontend_arm(&front, "IfWrap");
    if !(ifwrap.contains("{ model | busy = True }") && ifwrap.contains("{ model | log = \"off\" }"))
    {
        failures.push(format!("`IfWrap` must keep both model writes:\n{ifwrap}"));
    }
    // A helper on the path runs as a client copy that takes the RPC first; one
    // copy however many arms call it.
    let copies = front.matches("\nopenItemSpaClient_ spaRpc_ ").count();
    if copies != 1 {
        failures.push(format!(
            "one client copy of `openItem` expected, found {copies}"
        ));
    }
    if !frontend_arm(&front, "HelperPipe id").contains("(openItemSpaClient_ spaRpc_)") {
        failures.push("`HelperPipe` must call the client copy through the pipe".into());
    }
    // A pure helper in tail position is called as it is (no copy).
    if front.contains("keepHelperSpaClient_") {
        failures.push("`keepHelper` reaches no server: no client copy".into());
    }
    // The cross-module helper is copied into its module's client subset.
    if !remote.contains("\npickSpaClient_ spaRpc_ ") {
        failures.push(format!(
            "Remote's client subset must hold `pickSpaClient_`:\n{remote}"
        ));
    }
    if !frontend_arm(&front, "CrossHelper").contains("(Remote.pickSpaClient_ spaRpc_)") {
        failures.push("`CrossHelper` must call `Remote.pickSpaClient_`".into());
    }
    // A copy's annotation takes the helper's own command type (`Cmd msg` for
    // a helper polymorphic in its Msg), and is left out for an alias result.
    if !front.contains("\npolyPickSpaClient_ : Cmd msg -> (Result Error String -> msg) -> Model -> ( Model, Cmd msg )\n") {
        failures.push("`polyPick`'s copy must take `Cmd msg`".into());
    }
    if !front.contains("\nmultiPickSpaClient_ : Cmd Msg -> Int -> Model -> ( Model, Cmd Msg )\n") {
        failures.push("`multiPick`'s copy must flatten its multi-line annotation".into());
    }
    if front.contains("aliasPickSpaClient_ :") || front.contains("noAnnoSpaClient_ :") {
        failures.push("an alias result or a missing annotation gives the copy none".into());
    }
    // An async head whose client made the write applies no write-set.
    let applied = frontend_arm(&front, "AppliedIfWrap (Ok resp)");
    if applied.contains("resp.busy") || applied.contains("resp.log") {
        failures.push(format!("AppliedIfWrap must apply no write-set:\n{applied}"));
    }

    for ctor in [
        "ModelTaint",
        "CondTaint",
        "Mixed",
        "LetTask",
        "Forced",
        "FarHelper",
        "Recursive",
        "ByName",
        "Wrapped",
    ] {
        let arms = frontend_arms_of(&front, ctor);
        if arms.is_empty() || arms.iter().any(|a| arm_rpc_kind(a) != "hold") {
            failures.push(format!("`{ctor}` must hold:\n{}", arms.join("\n")));
        }
        if !log.contains(&format!("`{ctor}")) || !log.contains("holds later Msgs") {
            failures.push(format!("`{ctor}` holds: the build must say so and name it"));
        }
    }
    assert!(
        failures.is_empty(),
        "async server arms:\n{}\n\n--- report ---\n{log}\n--- frontend ---\n{front}",
        failures.join("\n")
    );
}

/// examples/72-ai-support-desk: `Select` (a helper) and `Redraft` (a `case`)
/// show their selection and busy label at once on `--target web:app`, as on
/// Sky.Live: their RPCs are async, and the build prints no hold note for them.
/// The result arms `Drafted`, `Loaded` and `StatusRead` write only fields the
/// view reads (`busy`, `notice`, `ai`), so they stay in the client (v0.33.0:
/// they were promoted when a whole-model read did not narrow). `Sent` writes
/// `selected = 0`, which `Send` and `Redraft` read on the server, so it is
/// promoted (§30) and `Send`, whose result it is, holds. The example is an
/// `App.app`, so this is the real `--target web:app` build (the App -> Spa
/// synthesis, then the split).
#[test]
#[cfg(unix)]
fn example_72_select_redraft_send_are_async() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../examples/72-ai-support-desk"),
        &proj,
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "web:app build failed:\n{log}");
    let front = std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky"))
        .or_else(|_| std::fs::read_to_string(proj.join(".split/frontend/src/Main.sky")))
        .expect("generated frontend module");
    let _ = std::fs::remove_dir_all(&proj);
    for ctor in ["Select id", "Redraft"] {
        let arm = frontend_arm(&front, ctor);
        assert_eq!(
            arm_rpc_kind(arm),
            "async",
            "`{ctor}` must be async:\n{arm}\n--- build ---\n{log}"
        );
        assert!(
            !log.contains(&format!("`{ctor}` holds")),
            "`{ctor}` must have no hold note:\n{log}"
        );
    }
    for ctor in ["Drafted", "Loaded", "StatusRead"] {
        assert!(
            !log.contains(&format!("`{ctor} (")),
            "`{ctor}` writes only what the view reads: no promotion:\n{log}"
        );
    }
    assert!(
        log.contains("`Send` holds later Msgs while its request runs"),
        "`Sent` computes `selected`, which a server arm reads, so `Send` holds:\n{log}"
    );
}

fn async_identity_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-async-identity")
}

/// Sky.Spa: the signed-session identity comes from the signed cookie on the
/// server, never from the client's model. An arm that branches on it or
/// writes it holds (the client cannot make the server's write), with a note;
/// an arm that does not touch it runs async. When the app's guard reads the
/// identity, the client cannot know whether the guard lets a write happen, so
/// every arm that writes the model holds.
#[test]
fn identity_arms_hold_and_a_guard_on_identity_holds_every_write() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (log, out) = spa_split_into(&async_identity_fixture_dir().join("src/Main.sky"));
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    for ctor in ["LogIn", "IdentityCond", "IdentityWrite"] {
        let arm = frontend_arm(&front, ctor);
        assert_eq!(arm_rpc_kind(arm), "hold", "`{ctor}` must hold:\n{arm}");
        assert!(
            log.contains(&format!("`{ctor}` holds later Msgs")) && log.contains("signed identity"),
            "`{ctor}` must have a note naming the identity:\n{log}"
        );
    }
    let plain = frontend_arm(&front, "Plain");
    assert_eq!(
        arm_rpc_kind(plain),
        "async",
        "`Plain` must be async:\n{plain}"
    );

    // The same app with a guard that reads the identity.
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&async_identity_fixture_dir(), &proj);
    let main = proj.join("src/Main.sky");
    let mut src = std::fs::read_to_string(&main).unwrap();
    src.push_str(
        "\n\nspaGuard_ : Msg -> Model -> Result Error ()\nspaGuard_ _ model =\n    case model.session of\n\n        Just _ ->\n            Ok ()\n\n        Nothing ->\n            Ok ()\n",
    );
    std::fs::write(&main, src).unwrap();
    let (log, out) = spa_split_into(&main);
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    let _ = std::fs::remove_dir_all(&proj);
    let plain = frontend_arm(&front, "Plain");
    assert_eq!(
        arm_rpc_kind(plain),
        "hold",
        "with a guard on the identity, `Plain` must hold:\n{plain}"
    );
    assert!(
        log.contains("`Plain` holds later Msgs") && log.contains("App.withGuard"),
        "`Plain` must have a note naming the guard:\n{log}"
    );
}

fn async_app_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-async-app")
}

/// A `Std.App` app whose `update` sits in a sibling module laid out with
/// two-space indentation: `Pick` (a helper) and `Toggle` (a `case`) run async
/// under `--target web:app`, and both trees build. The client arms, written at
/// column 8 in the generated `update`, move right as a block (before v0.27.9
/// their bodies stayed at column 6 and the generated `update` did not parse).
#[test]
#[cfg(unix)]
fn std_app_sibling_update_two_space_layout_runs_async_and_builds() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&async_app_fixture_dir(), &proj);
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let split = if proj.join(".skyapp/web-app/.split").is_dir() {
        proj.join(".skyapp/web-app/.split")
    } else {
        proj.join(".split")
    };
    let logic = std::fs::read_to_string(split.join("frontend/src/Logic.sky")).unwrap_or_default();
    let backend_built = split.join("backend/sky-out/app").is_file();
    let frontend_built = dist_has_wasm(&split.join("frontend/dist"));
    let trust = std::fs::read_to_string(proj.join("sky-out/spa-trust.txt")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(output.status.success(), "web:app build failed:\n{log}");
    // v0.33.0 P3: `saved` is stored by `Drafted (Ok s)` in `Logic.update`;
    // the entry imports `Msg(..)`, so the backend tags it like an entry arm.
    assert!(
        trust.contains("saved: source") && !trust.contains("outside the entry module"),
        "a storer arm in a sibling `update` is tagged:\n{trust}"
    );
    assert!(
        !log.contains("[W1108]"),
        "no signed field is left unchecked:\n{log}"
    );
    assert!(
        backend_built && frontend_built,
        "both trees must build:\n{log}"
    );
    for ctor in ["Pick n", "Toggle"] {
        let arm = frontend_arm(&logic, ctor);
        assert_eq!(
            arm_rpc_kind(arm),
            "async",
            "`{ctor}` must be async:\n{logic}"
        );
    }
    assert!(
        logic.contains("\npickSpaClient_ spaRpc_ n model ="),
        "the helper `pick` must have a client copy:\n{logic}"
    );
}

/// A server arm's command is read through the shapes the split used to give up
/// on: a `let`-bound command list chosen by an `if`, `Cmd.batch (xs ++ ys)`, and
/// a `let`-bound local function returning `( model, cmd )` (`refuse msg = …`,
/// and `remind = \msg -> …` whose command is a perform). Before, the arm fell
/// back to "any `Msg` may be its follow-up", so `Send` itself got a follow-up
/// codec, and the perform inside the local function was never seen. Now the
/// follow-ups are read exactly: `Sent` and `Reminded`, and nothing else.
#[test]
fn a_command_built_by_local_helpers_and_an_if_list_is_read_exactly() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-follow-local-helper", &[]);
    assert!(out.status.success(), "the app must build:\n{log}");
    assert!(
        !log.contains("could not be read"),
        "every server command is readable here:\n{log}"
    );
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains("\"Sent\" ->") && front.contains("\"Reminded\" ->"),
        "both follow-ups decode in the client:\n{front}"
    );
    assert!(
        !front.contains("\"Send\" ->"),
        "`Send` is never a follow-up, so it gets no follow-up codec:\n{front}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A server arm whose command cannot be read makes every `Msg` constructor a
/// possible follow-up, so the client's follow-up decoder covers the whole
/// union. It was an `else if` chain, one nesting level per constructor, and a
/// `Msg` of a few hundred constructors passed the parser's nesting limit: the
/// frontend failed with hundreds of parse errors in `spaDecodeFollow_`
/// (`nested too deeply`, then `expected …`). Now the decoder is one flat `case`
/// and the app builds. One constructor carries a function, so it has no codec
/// and the split warns that it does not cross.
#[test]
fn an_unreadable_command_over_a_large_msg_builds() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let n = 300;
    let ctors: String = (0..n).map(|i| format!("    | Pick{i} Int\n")).collect();
    let arms: String = (0..n)
        .map(|i| {
            format!(
                "        Pick{i} k ->\n            ( {{ model | out = String.fromInt k }}, Cmd.none )\n\n"
            )
        })
        .collect();
    let main_sky = format!(
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.String as String\n\
         import Sky.Core.Time as Time\n\
         import Std.App as App\n\
         import Std.Ui as Ui\n\n\n\
         type alias Model =\n    {{ out : String }}\n\n\n\
         type Msg\n    = Fetch\n    | Fetched (Result Error ())\n    | Hold (Int -> Int)\n{ctors}\n\n\
         init : () -> ( Model, Cmd Msg )\n\
         init _ =\n    ( {{ out = \"\" }}, Cmd.none )\n\n\n\
         -- A helper picks the follow-up, so the split cannot read it.\n\
         after : Result Error () -> Msg\n\
         after r =\n    Fetched r\n\n\n\
         update : Msg -> Model -> ( Model, Cmd Msg )\n\
         update msg model =\n    case msg of\n\
         \x20       Fetch ->\n            ( model, Cmd.perform (Time.sleep 10) after )\n\n\
         \x20       Fetched _ ->\n            ( {{ model | out = \"fetched\" }}, Cmd.none )\n\n\
         \x20       Hold f ->\n            ( {{ model | out = String.fromInt (f 1) }}, Cmd.none )\n\n\
         {arms}\n\
         main =\n    App.run\n        (App.app\n            {{ init = init\n            , update = update\n            , view =\n                \\m ->\n                    Ui.column []\n                        [ Ui.text (\"OUT=\" ++ m.out)\n                        , Ui.button [] {{ onPress = Just Fetch, label = Ui.text \"fetch\" }}\n                        ]\n            , subscriptions = \\_ -> Sub.none\n            }}\n            |> App.withNotFound ()\n        )\n"
    );
    let proj = scratch_std_app("followlarge", &main_sky);
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success() && !log.contains("nested too deeply"),
        "a large Msg with an unreadable server command must build:\n{}",
        &log[log.len().saturating_sub(4000)..]
    );
    assert!(
        log.contains("could not be read") && log.contains("`Hold`"),
        "the split still says which command it could not read, and that \
         `Hold` (no codec) does not cross:\n{}",
        &log[log.len().saturating_sub(4000)..]
    );
    let front = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        front.contains(&format!("\"Pick{}\" ->", n - 1)),
        "the fallback decoder covers every Msg with a codec"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A pure helper in a server module keeps the import it uses in its client
/// copy. `Leads` opens the database (server-only), and its pure `scope` builds
/// a `Store.Cond` with `SqlString`, which `import Std.Db as Db exposing
/// (SqlValue(..))` brings in. The client copy of `Leads` used to drop that
/// import (its usage gate saw `Db` and `SqlValue`, never the constructors), and
/// the entry dropped every server-only import outright: the frontend failed
/// with `Undefined name: SqlString` in both. Now each copy keeps an import
/// while a name it binds is used, and still drops the server code.
#[test]
fn a_pure_helper_keeps_the_server_module_import_its_constructor_needs() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (proj, out, log) = web_app_build("spa-db-helper-import", &[]);
    assert!(
        out.status.success() && !log.contains("Undefined name"),
        "the app must build:\n{log}"
    );
    let leads = split_file(&proj, "frontend/src/Leads.sky");
    assert!(
        leads.contains("import Std.Db as Db exposing (SqlValue(..))")
            && leads.contains("scope session id ="),
        "the client copy keeps `scope` and the import it uses:\n{leads}"
    );
    assert!(
        !leads.contains("Db.open") && !leads.contains("countFor session id ="),
        "the server code stays out of the client:\n{leads}"
    );
    let main = split_file(&proj, "frontend/src/Main.sky");
    assert!(
        main.contains("import Std.Db as Db exposing (SqlValue(..))"),
        "the client entry keeps the import its view uses:\n{main}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// A local `type alias Plan` that shadows the `Plan` its module imports with
/// `exposing (..)`, in a server-tainted module whose pure `summary` the split
/// copies to the client, while the imported `Types.Plan` is a wire type. The
/// type-copy seed was BARE (`Plan`), so it also seeded the module's own
/// `Plan`: the split moved that alias into `Shared` (twice declared) and
/// stripped it from the module's client copy, where `summary : Plan -> Int`
/// then resolved to `Types.Plan` ("record is missing field(s): joined"). The
/// seed now carries each type's owning module (spa_split.rs
/// `seed_for_module`), so the local alias stays where it is declared.
#[test]
#[cfg(unix)]
fn split_keeps_a_local_alias_that_shadows_an_exposing_all_name() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-local-alias-shadow"),
        &proj,
    );
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let split = proj.join(".skyapp/web-app/.split");
    let other = std::fs::read_to_string(split.join("frontend/src/Other.sky")).unwrap_or_default();
    let shared = std::fs::read_to_string(split.join("frontend/src/Shared.sky")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);
    assert!(output.status.success(), "web:app build failed:\n{log}");
    assert!(
        other.contains("type alias Plan =\n    { rows : List String"),
        "the client copy of Other must keep its own Plan:\n{other}"
    );
    assert_eq!(
        shared.matches("type alias Plan =").count(),
        1,
        "Shared must declare the wire type Plan once (Types.Plan only):\n{shared}"
    );
    assert!(
        !shared.contains("rows : List String"),
        "Other's Plan is not a wire type and must not move into Shared:\n{shared}"
    );
}

/// v0.29.0: the auto-split's hold-free table reaches the client config, and
/// the wasm client builds with it. In the `spa-typing-hold` fixture `SetNote`
/// writes only `note`, so it may run during either hold; `SetQuery` writes
/// `query`, which `subscriptions` reads together with `searchedFor`, which
/// `RunSearch` writes, so it waits behind `RunSearch` but not behind
/// `SaveNote` (the analysis: rust/crates/project/tests/spa_typing_hold.rs).
/// The two holds that allow only `SetNote` share one entry (#350 C8).
#[test]
#[cfg(unix)]
fn spa_hold_free_table_reaches_the_client() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !required(Need::Go, have_go()) {
        return;
    }
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-typing-hold");
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&fixture, &proj);
    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "the fixture must build:\n{log}");
    let frontend =
        std::fs::read_to_string(proj.join(".skyapp/web-app/.split/frontend/src/Main.sky")).unwrap();
    assert!(
        frontend.contains(
            "|> SpaLib_.withHoldFree [ \"RunLookup RunSearch | SetNote\", \"SaveNote | SetCode SetNote SetQuery\" ]"
        ),
        "the client config must carry the hold-free table:\n{frontend}"
    );
    assert!(
        frontend.contains("SpaLib_.rpcHold runSearchReqCodec")
            && frontend.contains("SpaLib_.rpcHold saveNoteReqCodec"),
        "RunSearch and SaveNote write server data: both hold:\n{frontend}"
    );
    let _ = std::fs::remove_dir_all(&proj);
}

/// `sky watch` on a direct Sky.Spa entry (`Spa.app`) started no backend
/// (v0.29.2 second Judge, gap 4): it built the entry as a plain program. It
/// now splits it as `sky run` does and runs the generated backend, which
/// serves the wasm frontend.
#[test]
fn watch_on_a_spa_entry_splits_and_runs_the_backend() {
    if !required(Need::Go, have_go()) {
        return;
    }
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(
        clientonly_fixture_entry()
            .parent()
            .unwrap()
            .parent()
            .unwrap(),
        &proj,
    );
    let port = free_port();
    let log_path = proj.join("watch.log");
    let mut watch = ChildGroup::spawn(
        Command::new(SKY)
            .args(["watch", "src/Main.sky"])
            .current_dir(&proj)
            .env("PORT", port.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::fs::File::create(&log_path).unwrap())
            .stderr(std::fs::File::create(proj.join("watch.err")).unwrap()),
    )
    .expect("start sky watch");
    let up = wait_for_spa_backend(&log_path, 1200);
    let page = if up {
        curl_body_p(port, "/").unwrap_or_default()
    } else {
        String::new()
    };
    let _ = watch.stop();
    let log = format!(
        "{}\n{}",
        std::fs::read_to_string(&log_path).unwrap_or_default(),
        std::fs::read_to_string(proj.join("watch.err")).unwrap_or_default()
    );
    let _ = std::fs::remove_dir_all(&proj);
    assert!(up, "sky watch never started the Sky.Spa backend:\n{log}");
    assert!(
        page.contains(".wasm") || page.contains("spa-boot"),
        "the backend does not serve the wasm frontend:\n{page}\n{log}"
    );
}

fn spa_breaker_port_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-breaker-port")
}

/// Every generated `.sky` / `.go` file under `dir` (the split's own sources and
/// the Go it emits), skipping the staged browser bundle and the runtime library.
fn frontend_source_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            // `dist` is the staged browser bundle; `rt` is the embedded Go
            // runtime library, copied whole into every build (it defines
            // every kernel, used or not). The app's own emitted Go is what
            // must not call a Breaker or Sync kernel.
            if p.file_name().is_some_and(|n| n == "dist" || n == "rt") {
                continue;
            }
            frontend_source_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "sky" || x == "go") {
            out.push(p);
        }
    }
}

/// `Std.Breaker` (v0.30.0) is pure Sky on a `Std.Sync.Ref`, which lives on the
/// server only. An `App.app` update arm that calls a port through
/// `Breaker.call` must split into a server RPC: the frontend carries no
/// Breaker or Sync code (a wasm client holding its own breaker would count
/// failures per browser tab, not per server), both legs build, and the backend
/// answers the RPC by running the call through the breaker. The port is the
/// backend's own `/_sky/healthz`, so the round trip proves the breaker let a
/// real call through.
#[test]
#[cfg(unix)]
fn a_breaker_call_in_update_splits_to_a_server_rpc_and_answers() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let proj = scratch();
    let _ = std::fs::remove_dir_all(&proj);
    copy_tree(&spa_breaker_port_fixture_dir(), &proj);

    let output = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&proj)
        .output()
        .expect("run sky build --target web:app on the spa-breaker-port fixture");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let split = proj.join(".skyapp/web-app/.split");

    // ── Always-run split-shape leg. ──
    let back = std::fs::read_to_string(split.join("backend/src/Main.sky"))
        .unwrap_or_else(|e| panic!("generated backend entry must exist ({e}):\n{log}"));
    assert!(
        back.contains("SpaServer_.rpc \"POST /_rpc/Check\""),
        "the Breaker.call arm must become the server RPC /_rpc/Check:\n{back}"
    );
    assert!(
        back.contains("Breaker.call"),
        "the backend must run the call through the breaker:\n{back}"
    );
    let front = std::fs::read_to_string(split.join("frontend/src/Main.sky"))
        .expect("generated frontend entry must exist");
    assert!(
        front.contains("SpaLib_.rpc") && front.contains("/_rpc/Check"),
        "the client must reach the breaker through the RPC boundary:\n{front}"
    );

    // ── Go-gated: both legs build, the client has no breaker, the RPC answers. ──
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&proj);
        return;
    }
    assert!(
        output.status.success(),
        "--target web:app must build both legs:\n{log}"
    );
    let backend_dir = split.join("backend");
    let app_bin = backend_dir.join("sky-out/app");
    assert!(
        app_bin.is_file(),
        "the backend binary must be built:\n{log}"
    );
    assert!(
        dist_has_wasm(&split.join("frontend/dist")),
        "the frontend must build to a content-hashed wasm:\n{log}"
    );

    // The frontend's sources and its emitted Go hold no Breaker or Sync code.
    let mut files = Vec::new();
    frontend_source_files(&split.join("frontend"), &mut files);
    assert!(
        files
            .iter()
            .any(|p| p.extension().is_some_and(|x| x == "go")),
        "the frontend build must leave its emitted Go to inspect: {files:?}"
    );
    // Control: the same walk over the backend finds the breaker in the Go it
    // emits, so the frontend check below can fail.
    let mut back_files = Vec::new();
    frontend_source_files(&backend_dir, &mut back_files);
    assert!(
        back_files.iter().any(|p| {
            p.extension().is_some_and(|x| x == "go")
                && std::fs::read_to_string(p).is_ok_and(|t| t.contains("Breaker"))
        }),
        "the backend's emitted Go must carry the breaker: {back_files:?}"
    );
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        if f.extension().is_some_and(|x| x == "go") {
            // The emitted Go: no breaker and no Sync kernel at all.
            for needle in ["Breaker", "Sync_newRef", "Sync_update"] {
                assert!(
                    !text.contains(needle),
                    "the client's emitted Go carries server-only `{needle}` in {}",
                    f.display()
                );
            }
        } else {
            // The generated Sky: no use of the breaker or a Ref. The copied
            // header comment and the `import` line (pruned by the build, as
            // the Go check shows) are not uses.
            for line in text.lines() {
                let code = line.trim_start();
                if code.starts_with("--") || code.starts_with("import ") {
                    continue;
                }
                for needle in ["Breaker.", "Sync."] {
                    assert!(
                        !code.contains(needle),
                        "the client uses server-only `{needle}` in {}: {line}",
                        f.display()
                    );
                }
            }
        }
    }

    std::fs::create_dir_all(backend_dir.join("data")).unwrap();
    let port = free_port();
    let log_path = backend_dir.join("server.log");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut child = ChildGroup::spawn(
        Command::new(&app_bin)
            .current_dir(&backend_dir)
            .env("PORT", port.to_string())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file),
    )
    .expect("spawn the compiled spa-breaker-port backend");
    if !wait_for_spa_backend(&log_path, 80) {
        let _ = child.kill();
        let server = std::fs::read_to_string(&log_path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&proj);
        panic!("spa-breaker-port backend never reported listening on :{port}:\n{server}");
    }
    // The page renders the Check button: an honest page sends it.
    let mut tab = open_tab(&proj, port, "/");
    let a = tab.rpc("Check", "{}", &[]);
    child.kill();
    let server = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&proj);

    let (code, body) = (a.status, a.body);
    assert_eq!(
        code, 200,
        "/_rpc/Check must answer 200; body {body:?}\n{server}"
    );
    assert!(
        body.contains("port 200"),
        "the breaker must let the port call through and the answer reach the model, was {body:?}\n{server}"
    );
}

/// A STDLIB record alias in a Msg crosses the split (v0.34.0). The fixture's
/// `GotChallenge (Result Error Passkey.Challenge)` is a server task's result
/// read by a client arm, and `PasskeyAnswer Passkey.Answer` an island event
/// read by a server arm. Both records are declared in `Std.Auth.Passkey`, not
/// in the project. Before, the split's shape table held only project and
/// dependency records, so these reached the codec resolver as anonymous rows
/// and the build failed with "no codec for an anonymous record". Now `Shared`
/// names them by their module and derives their codecs, and the build
/// succeeds.
#[test]
#[cfg(unix)]
fn a_stdlib_record_alias_in_a_msg_crosses_the_split() {
    let _build_lock = BUILD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let root = scratch();
    let _ = std::fs::remove_dir_all(&root);
    copy_tree(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/spa-stdlib-record-msg"),
        &root,
    );
    let out = Command::new(SKY)
        .args(["build", "--target", "web:app", "src/Main.sky"])
        .current_dir(&root)
        .output()
        .expect("run sky build --target web:app");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !log.contains("anonymous record") && !log.contains("no codec"),
        "a stdlib record alias must cross the wire:\n{log}"
    );
    let shared = split_file(&root, "shared/Shared.sky");
    assert!(
        shared.contains("import Std.Auth.Passkey as SpaTy_Std_Auth_Passkey_")
            && shared.contains("SpaTy_Std_Auth_Passkey_.Challenge")
            && shared.contains("SpaTy_Std_Auth_Passkey_.Answer"),
        "Shared names the stdlib records by their module:\n{shared}"
    );
    if !required(Need::Go, have_go()) {
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    assert!(out.status.success(), "the web:app build failed:\n{log}");
    let _ = std::fs::remove_dir_all(&root);
}
