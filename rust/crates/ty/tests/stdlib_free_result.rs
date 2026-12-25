//! CAST gate: a trusted stdlib signature must not be an unchecked cast.
//!
//! A stdlib function bound to a runtime kernel (`name = Ffi.kernel "Sym"`) is
//! trusted: the checker takes its annotation as the truth and never sees the Go
//! body. If the RESULT of such a signature has a type variable that no
//! parameter mentions, every caller picks that variable freely, so the
//! signature casts whatever the kernel returns to whatever the caller wants.
//! `Auth.verifyToken : Secret -> String -> Result Error a` was one: the claims
//! map came back typed as a `Dict String String`, a record, or an `Int`, as the
//! call site pleased, and the mismatch surfaced (if at all) as a run-time
//! narrowing panic far from the call.
//!
//! `any` in a result is the same hole for EVERY stdlib signature, kernel-bound
//! or Sky-bodied: each `any` occurrence is a fresh variable at every use
//! (`ty/src/lib.rs`, `Ty::Any`), so a result `any` is unlinked to the body.
//!
//! A Sky-bodied stdlib function with a free result variable is NOT flagged: its
//! body is type-checked against the annotation, so a free result variable there
//! is a genuine polymorphic value (`Html.text : String -> Html msg`).
//!
//! Each allowed exception is listed in [`ALLOWED`] with the reason it is sound.
//! The test fails on an unlisted hit and on a listed entry that no longer hits.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use syntax::ast::{self, AstNode};
use syntax::{SyntaxKind, SyntaxNode};

/// `Module.name` -> why the free / `any` result is sound. "Phantom" means the
/// result type never carries a value of that variable to the caller, so no cast
/// can happen through it.
const ALLOWED: &[(&str, &str)] = &[
    (
        "Sky.Core.Dict.empty",
        "phantom: the empty Dict holds no key or value",
    ),
    (
        "Sky.Core.Set.empty",
        "phantom: the empty Set holds no element",
    ),
    (
        "Sky.Core.Array.empty",
        "phantom: the empty Array holds no element",
    ),
    (
        "Sky.Core.Json.Decode.fail",
        "phantom: a decoder that always fails never yields an `a`",
    ),
    (
        "Std.Config.fail",
        "phantom: a decoder that always fails never yields an `a`",
    ),
    (
        "Std.Db.Decode.fail",
        "phantom: a decoder that always fails never yields an `a`",
    ),
    (
        "Sky.Core.System.exit",
        "bottom: the process exits, the call never returns",
    ),
    (
        "Sky.Core.Task.fail",
        "phantom: the task always fails, it never succeeds with an `a`",
    ),
    (
        "Sky.Core.Task.forever",
        "phantom: the loop ends only with an error, it never succeeds with a `b`",
    ),
    (
        "Sky.Core.Task.lazy",
        "phantom: the task always succeeds (the trampoline wraps the thunk in Ok), so it never fails with an `e`; a panic stays a classified panic",
    ),
    (
        "Sky.Core.Task.remaining",
        "phantom: the task always succeeds (`Task_remaining` returns Ok in both branches, `TestTaskRemaining_NothingWithoutADeadline` and the `remainingProbe` timeout tests in rt), so it never fails with an `e`",
    ),
    (
        "Sky.Core.Task.succeed",
        "phantom: the task always succeeds, it never fails with an `e`",
    ),
    (
        "Std.Cmd.none",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`",
    ),
    (
        "Std.Cmd.publish",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`; subscribers decode the payload with their own typed Sub",
    ),
    (
        "Std.Cmd.publishNoEcho",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`; subscribers decode the payload with their own typed Sub",
    ),
    (
        "Std.Cmd.toIsland",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`",
    ),
    (
        "Std.App.suspend",
        "phantom: a Cmd that only stops and resumes the process never delivers a `msg`; the resume reaches `update` through the app's own typed Sub.onResume",
    ),
    (
        "Std.Nav.pushUrl",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`; the route change reaches `update` through the app's own typed routing",
    ),
    (
        "Std.Nav.replaceUrl",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`; the route change reaches `update` through the app's own typed routing",
    ),
    // These exact DOM-only constructors carry no msg, task or toMsg. Evidence:
    // TestNavScrollPayloads and TestScrollNoDOMRunnersDoNotDispatch in rt.
    // scroll_phantom_exceptions_keep_their_exact_cmd_contract below pins their
    // concrete inputs, Cmd-only phantom result and exact runtime symbol.
    (
        "Std.Nav.scrollToTop",
        "phantom: the DOM-only scroll command never delivers a `msg`",
    ),
    (
        "Std.Nav.scrollIntoView",
        "phantom: the DOM-only scroll command never delivers a `msg`",
    ),
    (
        "Std.Nav.scrollIntoViewIfNeeded",
        "phantom: the DOM-only scroll command never delivers a `msg`",
    ),
    // Strict decoding constructs only those no-message scroll leaves, none,
    // or a classified-error command; it cannot decode a task/toMsg/Msg.
    // Evidence: TestScrollDecodedCommandsDoNotDispatchMessages in rt.
    (
        "Std.Spa.returnedScrolls",
        "phantom: strict decoding returns only no-message scroll batches or error commands",
    ),
    (
        "Std.Live.api",
        "phantom: an api route answers with its own Response and gives no page (`Live_api` holds only the method, pattern and handler), so no `page` value reaches the model; the variable lets it sit in a `List (Route page)` beside the page routes",
    ),
    (
        "Std.Spa.serverRoute",
        "phantom: a server route is a full browser navigation and gives no page (`Spa_serverRoute` holds only the method and pattern), so no `page` value reaches the model; the variable lets it sit in a `List (Route page)` beside the client routes",
    ),
    (
        "Std.Spa.reportError",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`",
    ),
    (
        "Std.Spa.reportRpcFailure",
        "phantom: a Cmd/Sub that only performs an effect never delivers a `msg`",
    ),
    (
        "Std.Sub.none",
        "phantom: the empty subscription delivers no `msg`",
    ),
    (
        "Std.Sync.newQueue",
        "phantom: a new queue is empty; `push`/`pop` fix `a` through the queue handle",
    ),
    (
        "Sky.Core.WebSocket.subscribeWebSocketRaw",
        "internal: not exported; only the typed Sub wrappers (onOpen/onMessage/onClose/onError) call it, and their signatures tie `msg` to the caller's function",
    ),
    (
        "Std.Cache.getRaw",
        "internal: not exported; `Cache.get : Cache k v -> k -> Task Error (Maybe v)` calls it and fixes `v` through the Cache handle",
    ),
    (
        "Std.Ui.ariaForDescription",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.collectHtmlAttrs",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.kernelAttr",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.renderElement",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.renderElementIn",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.renderNearby",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.renderNodeAs",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.renderText",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
    (
        "Std.Ui.toAttrAttribute",
        "internal: a Std.Ui render helper, not exported to apps",
    ),
];

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        if !dir.pop() {
            panic!("could not locate repo root (no sky-stdlib ancestor)");
        }
    }
}

fn collect_sky(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_sky(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("sky") {
            out.push(p);
        }
    }
}

fn types_under(n: &SyntaxNode) -> Vec<SyntaxNode> {
    n.children()
        .filter(|c| ast::Type::can_cast(c.kind()))
        .collect()
}

/// Every type variable name under `n` (`any` included).
fn vars(n: &SyntaxNode, out: &mut Vec<String>) {
    if n.kind() == SyntaxKind::TypeVar {
        let t = n.text().to_string();
        out.push(t.trim().to_string());
        return;
    }
    for c in n.children() {
        vars(&c, out);
    }
}

/// Split a signature into its parameter types and its final result type.
fn params_and_result(ty: &SyntaxNode) -> (Vec<SyntaxNode>, SyntaxNode) {
    let mut params = Vec::new();
    let mut cur = ty.clone();
    loop {
        // `(a -> b)` as a whole signature is still an arrow.
        if cur.kind() == SyntaxKind::TypeParen {
            if let Some(inner) = types_under(&cur).into_iter().next() {
                if inner.kind() == SyntaxKind::TypeFun {
                    cur = inner;
                    continue;
                }
            }
        }
        if cur.kind() != SyntaxKind::TypeFun {
            return (params, cur);
        }
        let parts = types_under(&cur);
        let [param, result] = parts.as_slice() else {
            return (params, cur);
        };
        params.push(param.clone());
        cur = result.clone();
    }
}

/// `Module.name` -> the violation, for every stdlib signature that breaks the
/// rule.
fn violations() -> BTreeMap<String, String> {
    let mut files = Vec::new();
    collect_sky(&repo_root().join("sky-stdlib"), &mut files);
    assert!(files.len() > 50, "stdlib not found");
    let mut out = BTreeMap::new();
    let db = load_stdlib_db();
    for path in files {
        let src = std::fs::read_to_string(&path).unwrap();
        let parse = syntax::parse(&src, base::FileId(0));
        let tree = parse.tree();
        let module = tree
            .module_header()
            .and_then(|h| h.name())
            .map(|n| n.text())
            .unwrap_or_default();
        // What an app can reach: the module's published values.
        let exported: Vec<String> = db
            .module_by_name(&module)
            .map(|m| {
                db.module_exports(m)
                    .values
                    .iter()
                    .map(|(n, _)| n.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let mut kernel_bound: Vec<String> = Vec::new();
        let mut annos: Vec<(String, SyntaxNode)> = Vec::new();
        for d in tree.decls() {
            match d {
                ast::Decl::Value(v) => {
                    let (Some(n), Some(b)) = (v.name(), v.body()) else {
                        continue;
                    };
                    let body = b.syntax().text().to_string();
                    let body = body.trim_start();
                    // `Ffi.kernel "Sym"` / `Ffi.callPure …` under any qualifier.
                    let head = body.split_whitespace().next().unwrap_or("");
                    if head.ends_with(".kernel")
                        || head.ends_with(".callPure")
                        || head.ends_with(".call")
                        || head.ends_with(".callTask")
                    {
                        kernel_bound.push(n.text().to_string());
                    }
                }
                ast::Decl::TypeAnno(a) => {
                    if let (Some(n), Some(t)) = (a.name(), a.ty()) {
                        annos.push((n.text().to_string(), t.syntax().clone()));
                    }
                }
                _ => {}
            }
        }
        for (name, ty) in annos {
            let (params, result) = params_and_result(&ty);
            let mut pv = Vec::new();
            for p in &params {
                vars(p, &mut pv);
            }
            let mut rv = Vec::new();
            vars(&result, &mut rv);
            let key = format!("{module}.{name}");
            let reach = if exported.contains(&name) {
                "exported"
            } else {
                "internal"
            };
            let sig = ty
                .text()
                .to_string()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if rv.iter().any(|v| v == "any") {
                out.insert(
                    key,
                    format!("[{reach}] `any` in the result: {name} : {sig}"),
                );
                continue;
            }
            if kernel_bound.contains(&name) {
                let mut free: Vec<&String> = rv.iter().filter(|v| !pv.contains(v)).collect();
                free.sort();
                free.dedup();
                if !free.is_empty() {
                    out.insert(
                        key,
                        format!(
                            "[{reach}] kernel result variable(s) {free:?} not in any parameter: \
                             {name} : {sig}"
                        ),
                    );
                }
            }
        }
    }
    out
}

#[test]
fn no_trusted_stdlib_signature_casts_its_result() {
    let found = violations();
    let allowed: BTreeMap<&str, &str> = ALLOWED.iter().copied().collect();
    let unlisted: Vec<String> = found
        .iter()
        .filter(|(k, _)| !allowed.contains_key(k.as_str()))
        .map(|(k, v)| format!("  {k}: {v}"))
        .collect();
    let stale: Vec<&&str> = allowed
        .keys()
        .filter(|k| !found.contains_key(**k))
        .collect();
    // An "internal" reason is only true while the helper stays unexported.
    let wrongly_internal: Vec<&String> = found
        .iter()
        .filter(|(k, v)| {
            v.starts_with("[exported]")
                && allowed
                    .get(k.as_str())
                    .is_some_and(|r| r.starts_with("internal"))
        })
        .map(|(k, _)| k)
        .collect();
    assert!(
        wrongly_internal.is_empty(),
        "these are allowed as internal helpers but are now exported: {wrongly_internal:?}"
    );
    assert!(
        unlisted.is_empty() && stale.is_empty(),
        "trusted stdlib signatures that cast their result.\n\
         Give the result a concrete type (or a variable a parameter fixes), or, if it is \
         genuinely sound, add it to ALLOWED with the reason:\n{}\n\
         ALLOWED entries that no longer apply (remove them):\n  {stale:?}",
        unlisted.join("\n")
    );
}

#[test]
fn the_gate_sees_the_known_shapes() {
    // Falsifiability: the scan must classify these real signatures the way the
    // rule says, or an empty ALLOWED list would pass vacuously.
    let found = violations();
    // A kernel with a phantom-only result stays visible to the scan (it is
    // allowed with a reason, not invisible).
    assert!(found.contains_key("Sky.Core.System.exit"), "{found:?}");
    // A Sky-bodied stdlib function with a free result is checked by the
    // type checker, so it is not a hit.
    assert!(!found.contains_key("Std.Html.text"), "{found:?}");
}

// The new exceptions are deliberately narrower than arbitrary free results.
// Check syntax structure, not whitespace or a formatted annotation string.
fn unparen_type(mut node: SyntaxNode) -> SyntaxNode {
    while node.kind() == SyntaxKind::TypeParen {
        let parts = types_under(&node);
        if parts.len() != 1 {
            break;
        }
        node = parts[0].clone();
    }
    node
}

fn type_atom_is(node: &SyntaxNode, kind: SyntaxKind, name: &str) -> bool {
    let node = unparen_type(node.clone());
    if node.kind() != kind {
        return false;
    }
    let identifiers: Vec<_> = node
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| {
            matches!(
                token.kind(),
                SyntaxKind::UpperIdent | SyntaxKind::LowerIdent
            )
        })
        .collect();
    identifiers.len() == 1 && identifiers[0].text() == name
}

fn scroll_phantom_signature_is_safe(signature: &SyntaxNode, string_inputs: usize) -> bool {
    let (params, result) = params_and_result(signature);
    if params.len() != string_inputs
        || params
            .iter()
            .any(|param| !type_atom_is(param, SyntaxKind::TypeCon, "String"))
    {
        return false;
    }
    let result = unparen_type(result);
    if result.kind() != SyntaxKind::TypeApp {
        return false;
    }
    let parts = types_under(&result);
    matches!(parts.as_slice(), [head, message]
        if type_atom_is(head, SyntaxKind::TypeCon, "Cmd")
            && type_atom_is(message, SyntaxKind::TypeVar, "msg"))
}

#[test]
fn scroll_phantom_exceptions_keep_their_exact_cmd_contract() {
    let contracts = [
        ("Std.Nav", "scrollToTop", 0, "Nav_scrollToTop"),
        ("Std.Nav", "scrollIntoView", 1, "Nav_scrollIntoView"),
        (
            "Std.Nav",
            "scrollIntoViewIfNeeded",
            1,
            "Nav_scrollIntoViewIfNeeded",
        ),
        ("Std.Spa", "returnedScrolls", 1, "Spa_scrollCommands"),
        ("Std.App", "suspend", 0, "Tui_suspend"),
    ];
    for (module, name, inputs, symbol) in contracts {
        let path = repo_root()
            .join("sky-stdlib")
            .join(module.replace('.', "/") + ".sky");
        let source = std::fs::read_to_string(path).unwrap();
        let parse = syntax::parse(&source, base::FileId(0));
        assert!(parse.errors().is_empty(), "{module}: invalid source");
        let tree = parse.tree();
        let annotation = tree
            .decls()
            .find_map(|decl| match decl {
                ast::Decl::TypeAnno(annotation)
                    if annotation.name().is_some_and(|n| n.text() == name) =>
                {
                    annotation.ty()
                }
                _ => None,
            })
            .expect("the audited phantom constructor must retain its annotation");
        assert!(scroll_phantom_signature_is_safe(annotation.syntax(), inputs),
            "{module}.{name}: exception covers only fixed String inputs and Cmd msg, never free Task/Result/data");
        let value = tree
            .decls()
            .find_map(|decl| match decl {
                ast::Decl::Value(value) if value.name().is_some_and(|n| n.text() == name) => {
                    Some(value)
                }
                _ => None,
            })
            .expect("the audited phantom constructor must retain its value");
        assert_eq!(
            value.params().map_or(0, |params| params.params().count()),
            0,
            "{module}.{name}: audited kernel alias must remain point-free"
        );
        let Some(ast::Expr::Call(call)) = value.body() else {
            panic!("{module}.{name}: expected audited kernel alias");
        };
        let parts = call.parts();
        let [callee, argument] = parts.as_slice() else {
            panic!("{module}.{name}: kernel alias arity changed");
        };
        assert!(matches!(callee, ast::Expr::QualRef(_)) && matches!(argument, ast::Expr::Literal(_)),
            "{module}.{name}: audited kernel binding must remain one qualified kernel call and a literal");
        let identifiers: Vec<_> = callee
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .filter(|token| {
                matches!(
                    token.kind(),
                    SyntaxKind::UpperIdent | SyntaxKind::LowerIdent
                )
            })
            .map(|token| token.text().to_string())
            .collect();
        assert_eq!(
            identifiers,
            vec!["Ffi".to_string(), "kernel".to_string()],
            "{module}.{name}: kernel binding changed"
        );
        let literal = argument
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_token())
            .find(|token| token.kind() == SyntaxKind::String)
            .expect("the audited kernel symbol must be a literal");
        assert_eq!(
            serde_json::from_str::<String>(literal.text()).unwrap(),
            symbol,
            "{module}.{name}: the no-message proof belongs to one exact runtime kernel"
        );
    }
}

#[test]
fn scroll_phantom_contract_rejects_general_free_results_and_inputs() {
    fn safe(signature: &str, inputs: usize) -> bool {
        let source = format!("module Main exposing (..)\naudit : {signature}\naudit = value\n");
        let parse = syntax::parse(&source, base::FileId(0));
        assert!(parse.errors().is_empty(), "synthetic annotation must parse");
        let annotation = parse
            .tree()
            .decls()
            .find_map(|decl| match decl {
                ast::Decl::TypeAnno(annotation) => annotation.ty(),
                _ => None,
            })
            .unwrap();
        scroll_phantom_signature_is_safe(annotation.syntax(), inputs)
    }
    assert!(safe("Cmd msg", 0));
    assert!(safe("(String) -> (Cmd (msg))", 1));
    for (signature, inputs) in [
        ("Task Error msg", 0),
        ("Result Error msg", 0),
        ("msg", 0),
        ("List msg", 0),
        ("Cmd (List msg)", 0),
        ("Cmd (msg, other)", 0),
        ("Cmd any", 0),
        ("String -> Result Error msg", 1),
        ("any -> Cmd msg", 1),
        ("msg -> Cmd msg", 1),
        ("String -> String -> Cmd msg", 1),
        ("String -> Cmd msg", 0),
    ] {
        assert!(
            !safe(signature, inputs),
            "unsafe phantom contract admitted: {signature}"
        );
    }
}

// ---- Auth.verifyToken : Secret -> Secret -> Result Error Json.Value ---------

fn load_stdlib_db() -> hir::SourceDb {
    let mut files = Vec::new();
    collect_sky(&repo_root().join("sky-stdlib"), &mut files);
    let mut db = hir::SourceDb::new();
    for path in files {
        let src = std::fs::read_to_string(&path).unwrap();
        let parse = syntax::parse(&src, base::FileId(0));
        let name = parse
            .tree()
            .module_header()
            .and_then(|h| h.name())
            .map(|n| n.text())
            .unwrap_or_default();
        if !name.is_empty() {
            db.add_module(&name, parse);
        }
    }
    db
}

fn check_main(main: &str) -> Vec<diagnostics::Diagnostic> {
    let mut db = load_stdlib_db();
    let mid = db.add_module("Main", syntax::parse(main, base::FileId(0)));
    ty::check_modules(&db, &[mid])
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .collect()
}

const AUTH_HEAD: &str = "module Main exposing (main)\n\
    import Sky.Core.Prelude exposing (..)\n\
    import Sky.Core.Dict as Dict exposing (Dict)\n\
    import Sky.Core.Json.Decode as Decode\n\
    import Sky.Core.Json.Encode exposing (Value)\n\
    import Sky.Core.Secret exposing (Secret)\n\
    import Std.Auth as Auth\n\
    import Std.Log exposing (println)\n\n";

#[test]
fn verify_token_claims_can_no_longer_be_cast_at_the_call_site() {
    // The old cast: the caller chose the claims type. Now a type error that
    // says what changed, with the decoder form and the migration anchor.
    let main = format!(
        "{AUTH_HEAD}verify : Secret -> Secret -> Result Error (Dict String String)\n\
         verify s t =\n    Auth.verifyToken s t\n\n\
         main =\n    println \"x\"\n"
    );
    let errs = check_main(&main);
    let e = errs
        .iter()
        .find(|d| d.code.0 == "E2001")
        .unwrap_or_else(|| panic!("expected [E2001], got {errs:?}"));
    let hint = e.suggestion.clone().unwrap_or_default();
    assert!(hint.contains("Decode.decodeValue"), "{hint}");
    assert!(
        hint.ends_with("See docs/migration/v0.27.md#auth-verifytoken-json"),
        "{hint}"
    );
}

#[test]
fn verify_token_claims_read_through_a_decoder_check_clean() {
    // The accepted twin: the claims are a Value, read with a decoder.
    let main = format!(
        "{AUTH_HEAD}verify : Secret -> Secret -> Result Error Value\n\
         verify s t =\n    Auth.verifyToken s t\n\n\
         subject : Secret -> Secret -> Result Error String\n\
         subject s t =\n    Auth.verifyToken s t\n        |> Result.andThen (Decode.decodeValue (Decode.field \"sub\" Decode.string))\n\n\
         main =\n    println \"x\"\n"
    );
    let errs = check_main(&main);
    assert!(errs.is_empty(), "{errs:?}");
}

// ---- Server.withCookie : String -> String -> String -> Response -> Response --

const SERVER_HEAD: &str = "module Main exposing (main)\n\
    import Sky.Core.Prelude exposing (..)\n\
    import Sky.Http.Server as Server exposing (Response)\n\
    import Std.Log exposing (println)\n\n";

#[test]
fn with_cookie_old_cookie_shape_points_at_add_cookie() {
    // The v0.26.1 pre-built-Cookie shape, which the `any` signature admitted.
    let main = format!(
        "{SERVER_HEAD}page : Response\npage =\n    Server.html \"hi\"\n        |> Server.withCookie (Server.cookie \"k\" \"v\")\n\n\
         main =\n    println \"x\"\n"
    );
    let errs = check_main(&main);
    let e = errs
        .iter()
        .find(|d| d.code.0 == "E2001")
        .unwrap_or_else(|| panic!("expected [E2001], got {errs:?}"));
    let hint = e.suggestion.clone().unwrap_or_default();
    assert!(hint.contains("Server.addCookie"), "{hint}");
    assert!(
        hint.ends_with("See docs/migration/v0.27.md#server-withcookie-typed"),
        "{hint}"
    );
}

#[test]
fn with_cookie_typed_forms_check_clean() {
    let main = format!(
        "{SERVER_HEAD}page : Response\npage =\n    Server.html \"hi\"\n        |> Server.withCookie \"k\" \"v\" \"Path=/; HttpOnly\"\n        |> Server.addCookie (Server.cookie \"k2\" \"v2\")\n\n\
         main =\n    println \"x\"\n"
    );
    let errs = check_main(&main);
    assert!(errs.is_empty(), "{errs:?}");
}
