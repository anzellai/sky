//! `spa_diff_harness` — the emitter for the Sky.Spa **differential split fuzzer**
//! (design: `docs/design/auto-testing.md`, mode A; goal:
//! `.claude/AUTONOMOUS_GOAL.md` phase 2).
//!
//! ## What it does
//! For each **phase-2-checkable** server branch of an auto-split app it emits a
//! `checkOne` arm that runs the branch's `update` **two ways** over the SAME
//! generated `(Model, Msg)` and asserts they agree:
//!
//! * **direct** — `update msg model` (the whole model in scope, no projection):
//!   the reference semantics a non-split app would run.
//! * **split** — the real Sky.Spa RPC round-trip, emitted from the SAME shared
//!   wire emitters the generator ships (`emit_build_req` → `emit_reconstruct` +
//!   `emit_ctor_app` → `update` → `emit_write_set_encode` → `emit_apply_delta`).
//!
//! A dropped read-set field, a dropped write-set field, or an un-renamed Msg-arg
//! / Model-field collision makes the split leg diverge from the direct leg — the
//! two production bugs this cycle, caught with **no hand-written oracle**. Because
//! both legs share the emitters, any bug in them is present on the split leg only
//! by *effect* (the direct leg never projects), so the diff localises it.
//!
//! ## Why it is sound (no false positives, nothing to seed)
//! The harness deliberately emits **only the read/write-set + msg-arg plumbing** —
//! NOT the guard, `withRequest`, or signed-session override the backend layers on.
//! Those are security overrides orthogonal to the plumbing; omitting them on BOTH
//! legs keeps the legs identical with respect to them, so identity is just another
//! Model field that round-trips through the wire equally on each leg. There is
//! therefore nothing to "seed" and nothing to "overlay away" (the two failure
//! modes the phase-2 design grill flagged): both legs are pure, deterministic
//! functions of `(Model, Msg)`, and the ONLY divergence source is the plumbing.
//!
//! ## The fence (which branches are checkable)
//! [`select_checkable`]. A branch is checkable iff it is a SERVER branch with a
//! derived RPC I/O (`io: Some`), it FORCES no run-position effect
//! ([`BranchVerdict::forces_effect`] — a DB read / fresh Uuid / clock is not
//! deterministic under identical stubs and is deferred to the phase-3 effect-mock
//! harness), and it is not a server-internal / chaining branch (grill fix 4 —
//! field-excluding those makes the check vacuous). A client-result root IS
//! checkable: its model write is empty, so the check is the LEAF and the
//! COMMAND each leg chose (below). A pure-typed kernel like `System.getenvOr` is
//! deterministic and does NOT force, so a branch reaching it stays checkable
//! (the `spa-derived-read` fixture).
//!
//! ## What it compares
//! * the MODEL each leg returns (a dropped read or write changes it);
//! * the COMMAND SHAPE each leg returns, with the LEAF that produced it: the
//!   harness's copy of `update` tags each `( model', cmd )` leaf's command with
//!   its leaf number (`Spa_diffTagCmd`), and `Spa_diffCmdShape` renders the
//!   result (`leaf3(perform)`). A read the request drops can leave the model
//!   equal and change only the branch: `if model.flag then ( model,
//!   Cmd.perform t Got ) else ( model, Cmd.none )`;
//! * for an async arm the client runs itself
//!   ([`crate::spa_partition::ClientModelPlan`], v0.27.9), the CLIENT leg,
//!   built by the split's own emitter ([`crate::spa_split::client_arm_body`]):
//!   the client must send the request (`rpc`) exactly where the direct leg's
//!   command is not `Cmd.none`, and, when the arm makes its own model write in
//!   the client, return the direct leg's model (the split applies no server
//!   write-set for that arm).
//!
//! Before the run it checks that every Model field took more than one value over
//! the generated models, so each branch that depends on a field (a `Bool`
//! flag) runs both ways.

use crate::spa_diff_gen::{GenModule, TypeResolver};
use crate::spa_partition::{BranchIo, ModelFieldTy, SpaPartitionReport};

/// A resolver that resolves NO nominal type — sufficient for an app whose Model
/// and Msg args are all scalars / `List` / `Maybe` / `Result` of scalars (the
/// `spa-derived-read` fixture). An app with a nominal record/union field needs
/// the HIR-backed resolver ([`HirTypeResolver`]); with this one such a field is
/// not generatable and `genModel` is withheld (loudly).
pub struct NoTypeResolver;
impl TypeResolver for NoTypeResolver {
    fn resolve(&self, _name: &str) -> Option<crate::spa_diff_gen::TypeDef> {
        None
    }
}

/// A resolver backed by a precomputed nominal-name → [`TypeDef`] map, built from
/// the project's own type declarations (unions + record aliases) with every
/// type resolved in its declaring module. This is the resolver the real `sky
/// spa-diff-fuzz` uses — it lets `genModel` / `genMsg` build values of the
/// app's nominal record/union types (the DS `Page` route union, `BasketLine`,
/// …). Keyed by module-qualified name (`Main.Page`): a qualified name resolves
/// only to exactly that declaration, so a stdlib type (`Std.Crypto.Cpace.Pending`)
/// never resolves to an app type of the same bare name. A bare name (the
/// annotation's `Msg`, a type whose declaring module is unknown) resolves to
/// the one declaration of that name, preferring the entry module's (`home`).
pub struct MapTypeResolver {
    map: std::collections::HashMap<String, crate::spa_diff_gen::TypeDef>,
    home: String,
}
impl MapTypeResolver {
    pub fn new(
        map: std::collections::HashMap<String, crate::spa_diff_gen::TypeDef>,
        home: String,
    ) -> Self {
        MapTypeResolver { map, home }
    }
}
impl TypeResolver for MapTypeResolver {
    fn resolve(&self, name: &str) -> Option<crate::spa_diff_gen::TypeDef> {
        if let Some(d) = self.map.get(name) {
            return Some(d.clone());
        }
        if name.contains('.') {
            return None;
        }
        if let Some(d) = self.map.get(&format!("{}.{name}", self.home)) {
            return Some(d.clone());
        }
        let mut hits = self
            .map
            .iter()
            .filter(|(k, _)| k.rsplit('.').next() == Some(name));
        match (hits.next(), hits.next()) {
            (Some((_, d)), None) => Some(d.clone()),
            _ => None,
        }
    }
}

/// One server route the fuzzer will diff.
#[derive(Clone, Debug)]
pub struct CheckableBranch {
    /// The Msg ctor name (`SetRegion`).
    pub ctor: String,
    /// The route's derived RPC read-set / write-set (the union over the
    /// constructor's server arms).
    pub io: BranchIo,
    /// The request's Msg-argument fields, with types — for `genMsg_<Ctor>`.
    pub msg_arg_tys: Vec<ModelFieldTy>,
    /// The constructor's arms in `case` order: a server arm is diffed, a client
    /// arm (the message never leaves the client) is not. Empty when the report
    /// carries no arm positions: one arm `<Ctor> <msg_args…>` is diffed.
    pub arms: Vec<crate::spa_partition::RouteArm>,
    /// The client leg of a server arm (by arm index) the client runs itself up
    /// to its leaves: the harness checks that it sends the request exactly on
    /// the direct leg's perform leaf. Empty when no arm has one.
    pub client_arms: std::collections::BTreeMap<usize, ClientArm>,
}

/// What the harness compares for a [`ClientArm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientLegCheck {
    /// An async arm that makes its own model write in the client (v0.27.9):
    /// the client's model must be the direct leg's model (the split applies no
    /// write-set from the server for it), and the client sends the request
    /// exactly where the direct leg's command is not `Cmd.none`.
    ModelAndSends,
    /// An async arm that writes nothing: the client sends the request exactly
    /// where the direct leg's command is not `Cmd.none`.
    Sends,
}

/// The client's copy of one server arm, as the split generates it
/// ([`crate::spa_split::client_arm_body`]) with the RPC replaced by the
/// harness's `rpc` stand-in.
#[derive(Clone, Debug)]
pub struct ClientArm {
    /// The arm's source pattern.
    pub pat: String,
    /// `update`'s Msg and model parameter names, which the body uses.
    pub msg_param: String,
    pub model_param: String,
    /// The arm body, laid out to follow a pattern at column 8.
    pub body: String,
    pub check: ClientLegCheck,
}

/// Apply the phase-2 fence to a partition report, returning the checkable
/// routes plus loud notes for every server route that was skipped and why.
pub fn select_checkable(report: &SpaPartitionReport) -> (Vec<CheckableBranch>, Vec<String>) {
    let mut out = Vec::new();
    let mut notes = Vec::new();

    // Routes excluded by the chaining analysis (grill fix 4). Server-internal
    // Msgs have no route at all. A client-result root is checked: its leaf and
    // command are what it decides.
    let excluded: std::collections::BTreeSet<String> =
        report.chaining_branches.iter().cloned().collect();
    let internal: std::collections::HashSet<String> =
        report.server_internal.iter().cloned().collect();
    let routes = match crate::spa_partition::server_routes(&report.branches, &internal) {
        Ok(r) => r,
        Err(e) => {
            notes.push(format!("skip every route: {e}"));
            return (out, notes);
        }
    };
    for r in routes {
        let ctor = r.ctor.clone();
        if r.forces_effect {
            notes.push(format!(
                "skip `{ctor}`: forces a run-position effect (DB / clock / fresh Uuid) — deferred to the phase-3 effect-mock harness"
            ));
            continue;
        }
        if excluded.contains(&ctor) {
            notes.push(format!(
                "skip `{ctor}`: chaining root (field-excluding its writes would make the check vacuous)"
            ));
            continue;
        }
        // The harness re-emits each arm's pattern; an arm with no source
        // position (a report without arm shapes) is emitted as one simple
        // `<Ctor> <msg_args…>` arm, which is only sound when it is the only arm.
        let positioned = r.arms.iter().all(|a| a.index.is_some());
        if !positioned && r.arms.len() > 1 {
            notes.push(format!(
                "skip `{ctor}`: its arms carry no source position, so the harness cannot keep their order"
            ));
            continue;
        }
        out.push(CheckableBranch {
            ctor,
            io: r.io.clone(),
            msg_arg_tys: r.msg_arg_tys.clone(),
            arms: if positioned {
                r.arms.clone()
            } else {
                Vec::new()
            },
            client_arms: std::collections::BTreeMap::new(),
        });
    }
    (out, notes)
}

/// The emitted harness.
#[derive(Debug, Default)]
pub struct HarnessOutput {
    /// The Sky source SNIPPET to append to a copy of the entry module (whose
    /// `main` has been stripped): the generator prelude + `genModel` + `genMsg` +
    /// per-branch `checkOne` arms + the fuzz driver + a new `main`.
    pub snippet: String,
    /// Loud skips (a branch whose Msg / Model could not be generated, a fence
    /// skip carried in from [`select_checkable`], …).
    pub notes: Vec<String>,
    /// The ctors the harness actually diffs (a `checkOne` arm was emitted AND a
    /// `genMsg_<Ctor>` was generatable). Empty ⇒ the harness proves nothing.
    pub checked: Vec<String>,
    /// Extra imports the snippet needs (the caller merges these into the entry
    /// module's import list, deduped).
    pub required_imports: Vec<String>,
}

/// Emit the differential-fuzzer harness snippet.
///
/// * `model_type` / `msg_type` — the app's `Model` / `Msg` type names.
/// * `model_fields` — the Model's fields (`report.model_fields`).
/// * `checkable` — the fenced branch set ([`select_checkable`]).
/// * `resolver` — resolves nominal user types for the value generators.
/// * `iters` / `seed0` — the fuzz loop's iteration count + starting seed.
pub fn emit_harness(
    model_type: &str,
    msg_type: &str,
    model_fields: &[ModelFieldTy],
    checkable: &[CheckableBranch],
    resolver: &dyn TypeResolver,
    iters: usize,
    seed0: i64,
) -> HarnessOutput {
    let mut out = HarnessOutput::default();

    // --- generators -------------------------------------------------------
    let mut gen = GenModule::new(resolver);
    let model_ok = gen.emit_model(model_type, model_fields);
    if !model_ok {
        // A withheld genModel means a Model field was not generatable — the whole
        // harness cannot run (it needs a random Model). Surface it and emit
        // nothing runnable; the caller treats an empty `checked` as "not proven".
        let gout = gen.finish();
        out.notes.extend(gout.notes);
        out.notes.push(format!(
            "genModel for `{model_type}` was withheld — no runnable harness (a Model field's type is not generatable)"
        ));
        return out;
    }

    // A genMsg_<Ctor> per checkable branch (skips a branch whose args are not
    // generatable, with a note; that branch simply is not diffed).
    let mut checked: Vec<CheckableBranch> = Vec::new();
    for b in checkable {
        if gen.emit_msg(msg_type, &b.ctor, &b.msg_arg_tys) {
            checked.push(b.clone());
        }
    }
    gen.emit_msg_dispatch();
    let gout = gen.finish();
    out.notes.extend(gout.notes);

    if checked.is_empty() {
        out.notes
            .push("no checkable branch had a generatable Msg — harness proves nothing".to_string());
        out.snippet = gout.source;
        return out;
    }

    // --- checkOne + driver + main ----------------------------------------
    let model_field_names: Vec<String> = model_fields.iter().map(|f| f.name.clone()).collect();
    let mut s = String::new();
    s.push_str(&gout.source);
    s.push('\n');
    s.push_str(&emit_check_one(
        model_type,
        msg_type,
        model_fields,
        &model_field_names,
        &checked,
    ));
    s.push('\n');
    s.push_str(&emit_client_arms(&checked));
    s.push_str(&emit_driver(
        model_type,
        model_fields,
        resolver,
        iters,
        seed0,
    ));

    out.snippet = s;
    out.checked = checked.iter().map(|b| b.ctor.clone()).collect();
    // Imports the snippet needs. Every one is a UNIQUE alias the split
    // reserves (`SpaCmd_`, `SpaString_`, `SpaFfi_`, `SpaTask_`, `SpaDiffLog`,
    // `SpaDiffError`), always added: a second alias of a module the app may
    // already import under its own name, so it never collides with an app
    // binding (a project module named `String` or `Cmd` included).
    out.required_imports = vec![
        "import Std.Cmd as SpaCmd_".to_string(),
        "import Sky.Core.String as SpaString_".to_string(),
        "import Sky.Ffi as SpaFfi_".to_string(),
        "import Sky.Core.Task as SpaTask_".to_string(),
        "import Std.Log as SpaDiffLog".to_string(),
        "import Sky.Core.Error as SpaDiffError".to_string(),
    ];
    out
}

/// The harness's own `Ffi.kernel` bindings (runtime-go/rt/spa_diff_notjs.go)
/// and the `spaDiffLeaf_` tag its copy of `update` wraps each leaf's command
/// in. The tag lives in the module that declares `update`
/// ([`LEAF_TAG_DECL`]).
const KERNEL_DECLS: &str = "\
spaDiffCmdShape_ : cmd -> String\n\
spaDiffCmdShape_ =\n\
\x20   SpaFfi_.kernel \"Spa_diffCmdShape\"\n\
\n\
\n\
spaDiffRpcCmd_ : () -> cmd\n\
spaDiffRpcCmd_ =\n\
\x20   SpaFfi_.kernel \"Spa_diffRpcCmd\"\n\
\n\
\n\
-- A command shape that is `Cmd.none` (bare, or a tagged leaf).\n\
spaDiffIsNone_ : String -> Bool\n\
spaDiffIsNone_ s =\n\
\x20   s == \"none\" || (SpaString_.startsWith \"leaf\" s && SpaString_.endsWith \"(none)\" s)\n\
\n\
\n";

/// `spaDiffLeaf_ <n> (cmd)`: the leaf tag, appended to the module that declares
/// `update` (which then needs `import Sky.Ffi as Ffi`).
pub const LEAF_TAG_DECL: &str = "\
\n\
\n\
spaDiffLeaf_ : Int -> cmd -> cmd\n\
spaDiffLeaf_ =\n\
\x20   SpaFfi_.kernel \"Spa_diffTagCmd\"\n";

/// The client legs: one function per client arm, `case <msg> of <pat> -> <the
/// client's copy of the arm>`, laid out as the generated frontend lays it out
/// (pattern at column 8, body at its source column).
fn emit_client_arms(checked: &[CheckableBranch]) -> String {
    let mut s = String::from(KERNEL_DECLS);
    for b in checked {
        for (idx, a) in &b.client_arms {
            s.push_str(&format!(
                "{name} {msg} {model} =\n    case {msg} of\n        {pat} ->\n{body}\n\n        _ ->\n            ( {model}, SpaCmd_.none )\n\n\n",
                name = client_fn_name(&b.ctor, *idx),
                msg = a.msg_param,
                model = a.model_param,
                pat = a.pat,
                body = a.body,
            ));
        }
    }
    s
}

fn client_fn_name(ctor: &str, idx: usize) -> String {
    format!("spaDiffClient{ctor}{idx}_")
}

/// `checkOne : Model -> Msg -> Result String () ` — one arm per checkable branch,
/// each running the direct leg vs the split-plumbing leg and comparing.
fn emit_check_one(
    model_type: &str,
    msg_type: &str,
    model_fields: &[ModelFieldTy],
    model_field_names: &[String],
    checked: &[CheckableBranch],
) -> String {
    use crate::spa_split::{
        emit_apply_delta, emit_build_req, emit_ctor_app, emit_reconstruct, emit_write_set_encode,
    };

    let mut s = String::new();
    s.push_str("-- Differential split-fuzzer check: run each checkable branch two ways\n");
    s.push_str("-- (direct vs the Sky.Spa split plumbing) over the SAME (Model, Msg) and\n");
    s.push_str("-- assert they agree. A read/write-set drop or a Msg-arg collision diverges.\n");
    s.push_str(&format!(
        "spaDiffCheckOne : {model_type} -> {msg_type} -> Result String ()\n"
    ));
    s.push_str("spaDiffCheckOne model msg =\n");
    s.push_str("    case msg of\n");

    for b in checked {
        // The case patterns rebind the args by the names the request carries
        // (io.msg_args: an arm's own binders, or the positional names its
        // positional pattern binds), so `emit_build_req`'s bare-arg references
        // resolve. A client arm of the constructor is emitted first-match in
        // its place and not diffed: that message never reaches the backend.
        let arms: Vec<(String, bool)> = if b.arms.is_empty() {
            let pattern = if b.io.msg_args.is_empty() {
                b.ctor.clone()
            } else {
                format!("{} {}", b.ctor, b.io.msg_args.join(" "))
            };
            vec![(pattern, true)]
        } else {
            b.arms.iter().map(|a| (a.pat.clone(), a.server)).collect()
        };
        let build_req = emit_build_req(&b.io, "model", model_field_names);
        // reconstruct: `m = …` (+ `( base, _ ) = init ()` in the narrow shapes) at
        // 16-space indent, exactly the backend handler's `let` body indentation.
        let reconstruct = emit_reconstruct(&b.io, model_fields);
        let ctor_app = emit_ctor_app(&b.ctor, &b.io, model_fields);
        let resp_field_names: Vec<String> = if b.io.writes_whole_model {
            model_field_names.to_vec()
        } else {
            b.io.write_fields.clone()
        };
        let write_set = emit_write_set_encode(&b.io, &resp_field_names, "m2");
        // apply-delta returns the whole `( <model>, Cmd.none )` tuple; bind and
        // project the model. Trim its leading indent so it sits at 20 spaces.
        let apply = emit_apply_delta(&b.io, "model");
        let apply = apply.trim_start();

        let mut body = String::new();
        body.push_str("            let\n");
        body.push_str(&format!(
            "                p =\n                    {build_req}\n\n"
        ));
        body.push_str(&reconstruct);
        body.push('\n');
        body.push_str(&format!(
            "                ( m2, spaSplitCmd ) =\n                    update {ctor_app} m\n\n"
        ));
        body.push_str(&format!(
            "                resp =\n                    {write_set}\n\n"
        ));
        body.push_str(&format!(
            "                ( applied, _ ) =\n                    {apply}\n\n"
        ));
        body.push_str(
            "                ( direct, spaDirectCmd ) =\n                    update msg model\n\n",
        );
        body.push_str(
            "                spaDirectShape =\n                    spaDiffCmdShape_ spaDirectCmd\n\n",
        );
        body.push_str(
            "                spaSplitShape =\n                    spaDiffCmdShape_ spaSplitCmd\n",
        );
        let ctor = &b.ctor;
        for (i, (pattern, server)) in arms.iter().enumerate() {
            s.push_str(&format!("        {pattern} ->\n"));
            if !*server {
                s.push_str("            Ok ()\n\n");
                continue;
            }
            // The arm's index in `update`, when the report carries positions:
            // its client leg (if any) is keyed by it.
            let client = b
                .arms
                .get(i)
                .and_then(|a| a.index)
                .and_then(|idx| b.client_arms.get(&idx).map(|_| idx));
            s.push_str(&body);
            let check = client
                .and_then(|idx| b.client_arms.get(&idx))
                .map(|a| a.check);
            if let Some(idx) = client {
                s.push_str(&format!(
                    "\n                ( spaClientModel, spaClientCmd ) =\n                    {} msg model\n\n\
                     \x20               spaClientShape =\n                    spaDiffCmdShape_ spaClientCmd\n",
                    client_fn_name(ctor, idx)
                ));
            }
            s.push_str("            in\n");
            s.push_str("            if direct /= applied then\n");
            s.push_str(&format!(
                "                Err \"{ctor}: split-leg model diverged from the direct update (a read/write-set drop or a Msg-arg collision)\"\n\n"
            ));
            s.push_str("            else if spaDirectShape /= spaSplitShape then\n");
            s.push_str(&format!(
                "                Err (\"{ctor}: the split server took another leaf or command than the direct update (a dropped read): direct \" ++ spaDirectShape ++ \", split \" ++ spaSplitShape)\n\n"
            ));
            if check == Some(ClientLegCheck::ModelAndSends) {
                s.push_str("            else if direct /= spaClientModel then\n");
                s.push_str(&format!(
                    "                Err \"{ctor}: the client's own model write differs from the direct update (the split applies no server write-set for this async arm, so the client's write is the one that stays)\"\n\n"
                ));
            }
            match check {
                Some(_) => {
                    s.push_str("            else if (spaClientShape == \"rpc\") == spaDiffIsNone_ spaDirectShape then\n");
                    s.push_str(&format!(
                        "                Err (\"{ctor}: the client sends the request where the direct update's command is Cmd.none, or keeps Cmd.none where it is not: direct \" ++ spaDirectShape ++ \", client \" ++ spaClientShape)\n\n"
                    ));
                }
                None => {}
            }
            s.push_str("            else\n                Ok ()\n\n");
        }
    }

    // A catch-all: any ctor the generator did not produce is not diffed.
    s.push_str("        _ ->\n");
    s.push_str("            Ok ()\n\n\n");
    s
}

/// Does `t` have exactly one value: `()`, a union of one constructor whose
/// arguments each have one value, or a record or tuple of such fields? A type
/// the resolver does not know, a type variable and a recursive type past a
/// small depth are not (they keep the variety check).
fn one_valued(t: &ty::Ty, resolver: &dyn TypeResolver, depth: usize) -> bool {
    use crate::spa_diff_gen::TypeDef;
    if depth > 8 {
        return false;
    }
    match t {
        ty::Ty::Unit => true,
        ty::Ty::Tuple(xs) => xs.iter().all(|x| one_valued(x, resolver, depth + 1)),
        ty::Ty::Record(fs, None) => fs.iter().all(|(_, x)| one_valued(x, resolver, depth + 1)),
        ty::Ty::App(n, args) if args.is_empty() => {
            let name = n.as_str();
            match resolver.resolve(name) {
                Some(TypeDef::Union(ctors)) => {
                    ctors.len() == 1
                        && ctors[0]
                            .1
                            .iter()
                            .all(|x| one_valued(x, resolver, depth + 1))
                }
                Some(TypeDef::Record(fs)) => {
                    fs.iter().all(|(_, x)| one_valued(x, resolver, depth + 1))
                }
                None => false,
            }
        }
        _ => false,
    }
}

/// The fuzz driver + `main`. Pure loop (`genModel` + `genMsg` + `spaDiffCheckOne`
/// are pure); `main` prints and `Task.fail`s on the first divergence so the
/// process exits non-zero — the gate goes red. Before the loop it checks that
/// every Model field took more than one value over the generated models: a field
/// that never varies leaves the branches that test it half-run (a `Bool` flag
/// that is always `False` never runs the `then` branch).
fn emit_driver(
    model_type: &str,
    model_fields: &[ModelFieldTy],
    resolver: &dyn TypeResolver,
    iters: usize,
    seed0: i64,
) -> String {
    let checks = if model_fields.is_empty() {
        "\x20           Ok ()\n".to_string()
    } else {
        // Chain the per-field checks: the first failure wins.
        // A field whose type has ONE value (a page type of one constructor,
        // `()`, a record of such fields) cannot vary, and no branch can test
        // it: it is not checked. Requiring it to vary failed every app whose
        // `page` type has one constructor (Judge 6).
        let parts: Vec<String> = model_fields
            .iter()
            .filter(|f| !f.ty.as_ref().is_some_and(|t| one_valued(t, resolver, 0)))
            .map(|f| format!("spaDiffVaries_ (\\m -> m.{0} /= m0.{0}) \"{0}\" ms", f.name))
            .collect();
        if parts.is_empty() {
            "\x20           Ok ()\n".to_string()
        } else {
            format!("\x20           spaDiffAll_ [ {} ]\n", parts.join(", "))
        }
    };
    format!(
        "spaDiffOne : Seed -> Result String Seed\n\
         spaDiffOne s0 =\n\
         \x20   let\n\
         \x20       ( model, s1 ) =\n\
         \x20           genModel s0\n\n\
         \x20       ( msg, s2 ) =\n\
         \x20           genMsg s1\n\
         \x20   in\n\
         \x20   case spaDiffCheckOne model msg of\n\
         \x20       Ok _ ->\n\
         \x20           Ok s2\n\n\
         \x20       Err e ->\n\
         \x20           Err e\n\n\n\
         spaDiffLoop : Int -> Seed -> Int -> Result String Int\n\
         spaDiffLoop remaining s count =\n\
         \x20   if remaining <= 0 then\n\
         \x20       Ok count\n\n\
         \x20   else\n\
         \x20       case spaDiffOne s of\n\
         \x20           Ok s2 ->\n\
         \x20               spaDiffLoop (remaining - 1) s2 (count + 1)\n\n\
         \x20           Err e ->\n\
         \x20               Err e\n\n\n\
         -- The models the loop generates, in the same seed order.\n\
         spaDiffModels : Int -> Seed -> List {model_type} -> List {model_type}\n\
         spaDiffModels remaining s acc =\n\
         \x20   if remaining <= 0 then\n\
         \x20       acc\n\n\
         \x20   else\n\
         \x20       let\n\
         \x20           ( model, s1 ) =\n\
         \x20               genModel s\n\n\
         \x20           ( _, s2 ) =\n\
         \x20               genMsg s1\n\
         \x20       in\n\
         \x20       spaDiffModels (remaining - 1) s2 (model :: acc)\n\n\n\
         spaDiffAny_ : (a -> Bool) -> List a -> Bool\n\
         spaDiffAny_ p xs =\n\
         \x20   case xs of\n\
         \x20       [] ->\n\
         \x20           False\n\n\
         \x20       x :: rest ->\n\
         \x20           if p x then\n\
         \x20               True\n\n\
         \x20           else\n\
         \x20               spaDiffAny_ p rest\n\n\n\
         spaDiffVaries_ : (a -> Bool) -> String -> List a -> Result String ()\n\
         spaDiffVaries_ differs name ms =\n\
         \x20   if spaDiffAny_ differs ms then\n\
         \x20       Ok ()\n\n\
         \x20   else\n\
         \x20       Err (\"model field `\" ++ name ++ \"` took one value over every generated model, so a branch that tests it runs one way only\")\n\n\n\
         spaDiffAll_ : List (Result String ()) -> Result String ()\n\
         spaDiffAll_ rs =\n\
         \x20   case rs of\n\
         \x20       [] ->\n\
         \x20           Ok ()\n\n\
         \x20       (Err e) :: _ ->\n\
         \x20           Err e\n\n\
         \x20       (Ok _) :: rest ->\n\
         \x20           spaDiffAll_ rest\n\n\n\
         spaDiffCoverage : List {model_type} -> Result String ()\n\
         spaDiffCoverage ms =\n\
         \x20   case ms of\n\
         \x20       [] ->\n\
         \x20           Err \"no model was generated\"\n\n\
         \x20       m0 :: _ ->\n\
         {checks}\n\n\
         spaDiffRun : () -> Result String Int\n\
         spaDiffRun _ =\n\
         \x20   case spaDiffCoverage (spaDiffModels spaDiffIters spaDiffSeed0 []) of\n\
         \x20       Err e ->\n\
         \x20           Err e\n\n\
         \x20       Ok _ ->\n\
         \x20           spaDiffLoop spaDiffIters spaDiffSeed0 0\n\n\n\
         spaDiffIters : Int\n\
         spaDiffIters =\n\
         \x20   {iters}\n\n\n\
         spaDiffSeed0 : Seed\n\
         spaDiffSeed0 =\n\
         \x20   {seed0}\n\n\n\
         main : Task Error ()\n\
         main =\n\
         \x20   case spaDiffRun () of\n\
         \x20       Ok c ->\n\
         \x20           SpaDiffLog.println (\"spa-diff-fuzz ok: \" ++ SpaString_.fromInt c ++ \" checks passed\")\n\n\
         \x20       Err e ->\n\
         \x20           SpaDiffLog.println (\"spa-diff-fuzz FAIL: \" ++ e)\n\
         \x20               |> SpaTask_.andThen (\\_ -> SpaTask_.fail (SpaDiffError.unexpected (\"spa-diff-fuzz divergence: \" ++ e)))\n"
    )
}

/// The output of the model-fuzzer emitter.
#[derive(Debug, Default)]
pub struct ModelFuzzOutput {
    /// Sky source to append to a copy of the entry module (its `main` stripped):
    /// the generators + a driver that folds random Msgs through `update` from
    /// `init ()`.
    pub snippet: String,
    /// Loud skips (a Msg ctor whose args are not generatable, …).
    pub notes: Vec<String>,
    /// The Msg ctors the fuzzer can drive.
    pub covered: Vec<String>,
    /// Imports the snippet needs (merged by the caller, deduped).
    pub required_imports: Vec<String>,
    /// The snippet's own top-level definitions (left out of coverage).
    pub generated: Vec<String>,
}

/// Emit the MODEL FUZZER harness: a `genMsg` over the app's whole Msg union plus
/// a driver that starts from `init ()` and folds `iters` random Msgs through the
/// app's REAL `update`, asserting no unclassified panic (a panic crashes the
/// process → non-zero exit). This is the automatic net for ANY TEA app — Sky.Live
/// included — because it never touches the RPC split: it just exercises `update`.
/// Starting from `init` and applying arbitrary Msgs keeps every visited state
/// REACHABLE (a client can send any well-typed Msg, so a sound app must not panic
/// on any of them), which is what makes a no-panic assertion valid here.
pub fn emit_model_fuzz(
    model_type: &str,
    msg_type: &str,
    resolver: &dyn TypeResolver,
    iters: usize,
    seed0: i64,
    guided: bool,
) -> ModelFuzzOutput {
    let mut out = ModelFuzzOutput::default();
    let mut gen = GenModule::new(resolver);

    let tail = msg_type.rsplit('.').next().unwrap_or(msg_type);
    let Some(crate::spa_diff_gen::TypeDef::Union(ctors)) = resolver.resolve(tail) else {
        out.notes.push(format!(
            "Msg type `{msg_type}` did not resolve to a union — nothing to fuzz"
        ));
        return out;
    };
    for (ctor, arg_tys) in &ctors {
        let args: Vec<ModelFieldTy> = arg_tys
            .iter()
            .enumerate()
            .map(|(i, t)| ModelFieldTy {
                name: format!("a{i}"),
                ty_name: String::new(),
                codec: None,
                ty: Some(std::sync::Arc::new(t.clone())),
            })
            .collect();
        if gen.emit_msg(msg_type, ctor, &args) {
            out.covered.push(ctor.clone());
        }
    }
    gen.emit_msg_dispatch();
    let gout = gen.finish();
    out.notes.extend(gout.notes);
    if out.covered.is_empty() {
        out.notes
            .push("no Msg ctor was generatable — model fuzzer proves nothing".into());
        out.snippet = gout.source;
        return out;
    }

    let mut s = gout.source;
    s.push('\n');
    s.push_str(&format!(
        "-- Model fuzzer: from `init ()`, fold random Msg sequences through the REAL\n\
         -- `update`, asserting no unclassified panic. Reachable by construction (any\n\
         -- Msg is a valid client input). Applies to ANY TEA app — no Sky.Spa split\n\
         -- needed. The loop is the runtime's (runtime-go/rt/spa_fuzz.go): guided,\n\
         -- it keeps the sequences that reach a new `case` arm and mutates them.\n\
         spaFuzzGreybox : Int -> Seed -> model -> (Seed -> ( msg, Seed )) -> (msg -> model -> result) -> Bool -> String\n\
         spaFuzzGreybox =\n\
         \x20   SpaFfi_.kernel \"Spa_fuzzGreybox\"\n\n\n\
         spaFuzzIters : Int\n\
         spaFuzzIters =\n\
         \x20   {iters}\n\n\n\
         spaFuzzSeed0 : Seed\n\
         spaFuzzSeed0 =\n\
         \x20   {seed0}\n\n\n\
         spaFuzzGuided : Bool\n\
         spaFuzzGuided =\n\
         \x20   {guided_sky}\n\n\n\
         main : Task Error ()\n\
         main =\n\
         \x20   let\n\
         \x20       ( m0, _ ) =\n\
         \x20           init ()\n\n\
         \x20       summary =\n\
         \x20           spaFuzzGreybox spaFuzzIters spaFuzzSeed0 m0 genMsg update spaFuzzGuided\n\
         \x20   in\n\
         \x20   SpaDiffLog.println (\"model-fuzz ok: \" ++ summary)\n",
        guided_sky = if guided { "True" } else { "False" },
    ));
    let _ = model_type;
    // The harness's own top-level definitions: a coverage report leaves them
    // out (they are not the app's code).
    out.generated = s
        .lines()
        .filter_map(|l| l.split_once(" :").map(|(n, _)| n))
        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .filter(|n| n.starts_with(|c: char| c.is_ascii_lowercase()))
        .map(str::to_string)
        .collect();

    out.snippet = s;
    out.required_imports = vec![
        "import Sky.Core.String as SpaString_".to_string(),
        "import Std.Log as SpaDiffLog".to_string(),
        "import Sky.Ffi as SpaFfi_".to_string(),
    ];
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spa_diff_gen::{TypeDef, TypeResolver};
    use std::collections::HashMap;

    struct Env(HashMap<String, TypeDef>);
    impl TypeResolver for Env {
        fn resolve(&self, name: &str) -> Option<TypeDef> {
            self.0.get(name).cloned()
        }
    }
    fn env() -> Env {
        Env(HashMap::new())
    }

    fn f(name: &str, t: &str) -> ModelFieldTy {
        ModelFieldTy {
            name: name.to_string(),
            ty_name: t.to_string(),
            codec: None,
            ty: Some(std::sync::Arc::new(ty::Ty::app(t, vec![]))),
        }
    }

    // A `reads_whole_model` + `writes_whole_model` branch whose arg name COLLIDES
    // with a Model field — the region-switch shape. The emitted plumbing must read
    // the arg back under `spaMsgArg_scale`, not `p.scale`.
    #[test]
    fn collision_branch_reconstructs_arg_under_renamed_wire_field() {
        let model_fields = vec![f("n", "Int"), f("scale", "Int"), f("log", "String")];
        let io = BranchIo {
            reads_whole_model: true,
            read_fields: vec![],
            msg_args: vec!["scale".to_string()],
            writes_whole_model: true,
            write_fields: vec![],
            always_written: vec![],
            fresh_response: false,
        };
        let checkable = vec![CheckableBranch {
            ctor: "SetScaleArg".to_string(),
            io,
            msg_arg_tys: vec![f("scale", "Int")],
            arms: vec![],
            client_arms: Default::default(),
        }];
        let e = env();
        let out = emit_harness("Model", "Msg", &model_fields, &checkable, &e, 50, 7);
        assert_eq!(out.checked, vec!["SetScaleArg".to_string()]);
        // The arg rides the request AND is read back under the renamed field.
        assert!(
            out.snippet.contains("spaMsgArg_scale = scale"),
            "build_req must send the arg under the renamed wire field:\n{}",
            out.snippet
        );
        assert!(
            out.snippet
                .contains("update (SetScaleArg p.spaMsgArg_scale) m"),
            "ctor_app must read the arg back under the renamed field:\n{}",
            out.snippet
        );
        // Both legs present.
        assert!(
            out.snippet.contains("update msg model"),
            "direct leg missing"
        );
        assert!(
            out.snippet.contains("if direct /= applied then")
                && out
                    .snippet
                    .contains("else if spaDirectShape /= spaSplitShape then"),
            "diff missing (model and leaf/command)"
        );
        well_formed(&out.snippet);
    }

    // A narrow read-set / write-set branch: the request carries only the read
    // field(s) + args, the response only the write field(s).
    #[test]
    fn narrow_branch_carries_only_read_and_write_fields() {
        let model_fields = vec![f("count", "Int"), f("label", "String"), f("dirty", "Bool")];
        let io = BranchIo {
            reads_whole_model: false,
            read_fields: vec!["count".to_string()],
            msg_args: vec![],
            writes_whole_model: false,
            write_fields: vec!["count".to_string()],
            always_written: vec![],
            fresh_response: false,
        };
        let checkable = vec![CheckableBranch {
            ctor: "Inc".to_string(),
            io,
            msg_arg_tys: vec![],
            arms: vec![],
            client_arms: Default::default(),
        }];
        let e = env();
        let out = emit_harness("Model", "Msg", &model_fields, &checkable, &e, 50, 1);
        assert_eq!(out.checked, vec!["Inc".to_string()]);
        // Request built from the read field only; response from the write field.
        assert!(
            out.snippet.contains("count = model.count"),
            "req read field:\n{}",
            out.snippet
        );
        assert!(
            out.snippet
                .contains("( base, _ ) =\n                    init ()"),
            "narrow reconstruct seeds base from init:\n{}",
            out.snippet
        );
        assert!(
            out.snippet.contains("count = m2.count"),
            "resp write field:\n{}",
            out.snippet
        );
        well_formed(&out.snippet);
    }

    use crate::spa_partition::{BranchVerdict, SpaPartitionReport};

    fn bv(msg: &str, server: bool, io: Option<BranchIo>, forces: bool) -> BranchVerdict {
        BranchVerdict {
            msg: msg.to_string(),
            server,
            reason: String::new(),
            io,
            client_io: None,
            msg_arg_tys: vec![],
            forces_effect: forces,
            effect_families: vec![],
            session_state: Default::default(),
            arm: None,
            own_model_client: false,
            client_model: Err(crate::spa_partition::ClientModelHold {
                reason: String::new(),
                suggestion: String::new(),
            }),
        }
    }
    fn report_with(branches: Vec<BranchVerdict>) -> SpaPartitionReport {
        SpaPartitionReport {
            project: "t".into(),
            entry_module: "Main".into(),
            update_name: Some("update".into()),
            update_module_name: Some("Main".into()),
            branches,
            whole_update: None,
            tainted: vec![],
            model_fields: vec![],
            subscribes_topics: false,
            publishes: false,
            notes: vec![],
            init_model_server_reads: vec![],
            server_internal: vec!["Internal".into()],
            chaining_branches: vec!["Chained".into()],
            client_result: vec![("ClientRoot".into(), "GotIt".into())],
            server_chain_warnings: vec![],
            follow_up: vec![],
            settle: Default::default(),
            client_crypto: false,
            session_state: None,
            client_model_use: None,
            provenance: Default::default(),
            promoted: Default::default(),
        }
    }
    fn io_args(args: &[&str]) -> BranchIo {
        BranchIo {
            reads_whole_model: false,
            read_fields: vec!["a".into()],
            msg_args: args.iter().map(|s| s.to_string()).collect(),
            writes_whole_model: false,
            write_fields: vec!["a".into()],
            always_written: vec![],
            fresh_response: false,
        }
    }

    #[test]
    fn fence_selects_effect_free_server_branches_and_skips_the_rest() {
        let branches = vec![
            bv("SetRegion region", true, Some(io_args(&["region"])), false), // checkable
            bv("Pure", false, None, false),                                  // client → skip
            bv("Loads", true, Some(io_args(&[])), true),                     // forces effect → skip
            bv("Internal", true, Some(io_args(&[])), false), // server-internal → skip
            bv("Chained", true, Some(io_args(&[])), false),  // chaining → skip
            bv("ClientRoot", true, Some(io_args(&[])), false), // client-result root → leaf + command
        ];
        let (checkable, _notes) = select_checkable(&report_with(branches));
        let ctors: Vec<&str> = checkable.iter().map(|c| c.ctor.as_str()).collect();
        assert_eq!(
            ctors,
            vec!["SetRegion", "ClientRoot"],
            "the effect-free server branch and the client-result root are checkable"
        );
    }

    /// A case arm at `index` with pattern `pat` (and its positional form).
    fn arm_bv(msg: &str, server: bool, index: usize, pat: &str, positional: &str) -> BranchVerdict {
        let mut b = bv(msg, server, server.then(|| io_args(&["x"])), false);
        b.arm = Some(crate::spa_partition::ArmShape {
            index,
            pat_src: pat.to_string(),
            plain_args: false,
            positional_pat: Some(positional.to_string()),
            ctor_args: if server {
                vec![f("spaArg0_", "Int")]
            } else {
                vec![]
            },
        });
        b
    }

    #[test]
    fn fence_dedups_a_ctor_appearing_in_multiple_arms() {
        // Same ctor in two server arms → one route, diffed once (no duplicate
        // genMsg_<Ctor>), sending the whole argument positionally.
        let branches = vec![
            arm_bv("Toggle 0", true, 0, "Toggle 0", "Toggle (0 as spaArg0_)"),
            arm_bv("Toggle _", true, 1, "Toggle n", "Toggle (n as spaArg0_)"),
        ];
        let (checkable, _) = select_checkable(&report_with(branches));
        assert_eq!(checkable.len(), 1, "a repeated ctor is selected once");
        assert_eq!(checkable[0].io.msg_args, vec!["spaArg0_".to_string()]);
    }

    /// A constructor with a client arm before and after its server arm: the
    /// harness keeps the `case` order and diffs only the server arm (a message
    /// the client arm takes never reaches the backend).
    #[test]
    fn a_client_arm_of_a_server_ctor_keeps_its_place_and_is_not_diffed() {
        let branches = vec![
            arm_bv("Pick 1", false, 0, "Pick 1", "Pick (1 as spaArg0_)"),
            arm_bv("Pick 0", true, 1, "Pick 0", "Pick (0 as spaArg0_)"),
            arm_bv("Pick _", false, 2, "Pick n", "Pick (n as spaArg0_)"),
        ];
        let (checkable, _) = select_checkable(&report_with(branches));
        assert_eq!(checkable.len(), 1);
        let model_fields = vec![f("a", "Int")];
        let e = env();
        let out = emit_harness("Model", "Msg", &model_fields, &checkable, &e, 5, 1);
        let one = out
            .snippet
            .split("spaDiffCheckOne model msg =")
            .nth(1)
            .unwrap_or("");
        let at = |needle: &str| {
            one.find(needle)
                .unwrap_or_else(|| panic!("missing `{needle}`:\n{}", out.snippet))
        };
        assert!(at("        Pick 1 ->\n            Ok ()") < at("        Pick (0 as spaArg0_) ->"));
        assert!(at("        Pick (0 as spaArg0_) ->") < at("        Pick n ->\n            Ok ()"));
        assert!(one.contains("update (Pick p.spaArg0_) m"), "{one}");
        well_formed(&out.snippet);
    }

    /// A Model field whose type has one value (a `page` type of one
    /// constructor) is not in the variety check: it cannot vary, and the
    /// oracle failed every such app (Judge 6). A field of two constructors is
    /// still checked, so a branch that tests it must run both ways.
    #[test]
    fn a_one_constructor_field_is_not_in_the_variety_check() {
        let branch = || CheckableBranch {
            ctor: "Inc".to_string(),
            io: BranchIo {
                reads_whole_model: false,
                read_fields: vec!["count".to_string()],
                msg_args: vec![],
                writes_whole_model: false,
                write_fields: vec!["count".to_string()],
                always_written: vec![],
                fresh_response: false,
            },
            msg_arg_tys: vec![],
            arms: vec![],
            client_arms: Default::default(),
        };
        let page = ModelFieldTy {
            name: "page".to_string(),
            ty_name: "Page".to_string(),
            codec: None,
            ty: Some(std::sync::Arc::new(ty::Ty::app("Page", vec![]))),
        };
        let unit = ModelFieldTy {
            name: "nothing".to_string(),
            ty_name: "()".to_string(),
            codec: None,
            ty: Some(std::sync::Arc::new(ty::Ty::Unit)),
        };
        let fields = vec![f("count", "Int"), page, unit];
        let one = Env(HashMap::from([(
            "Page".to_string(),
            TypeDef::Union(vec![("HomePage".to_string(), vec![])]),
        )]));
        let out = emit_harness("Model", "Msg", &fields, &[branch()], &one, 50, 1);
        assert_eq!(out.checked, vec!["Inc".to_string()], "{:?}", out.notes);
        assert!(
            out.snippet.contains("\"count\" ms")
                && !out.snippet.contains("\"page\" ms")
                && !out.snippet.contains("\"nothing\" ms"),
            "{}",
            out.snippet
        );
        well_formed(&out.snippet);
        let two = Env(HashMap::from([(
            "Page".to_string(),
            TypeDef::Union(vec![
                ("HomePage".to_string(), vec![]),
                ("OtherPage".to_string(), vec![]),
            ]),
        )]));
        let out = emit_harness("Model", "Msg", &fields, &[branch()], &two, 50, 1);
        assert!(out.snippet.contains("\"page\" ms"), "{}", out.snippet);
    }

    #[test]
    fn withheld_model_yields_no_runnable_harness() {
        // A Model field whose type does not resolve → genModel withheld.
        let model_fields = vec![ModelFieldTy {
            name: "opaque".to_string(),
            ty_name: "Widget".to_string(),
            codec: None,
            ty: Some(std::sync::Arc::new(ty::Ty::app("Widget", vec![]))),
        }];
        let e = env();
        let out = emit_harness("Model", "Msg", &model_fields, &[], &e, 10, 1);
        assert!(out.checked.is_empty());
        assert!(
            out.notes.iter().any(|n| n.contains("withheld")),
            "notes: {:?}",
            out.notes
        );
    }

    // Bracket / paren balance, reused from spa_diff_gen's shape check.
    fn well_formed(src: &str) {
        let (mut paren, mut brack, mut brace) = (0i32, 0i32, 0i32);
        let mut in_str = false;
        let mut prev = ' ';
        for c in src.chars() {
            if in_str {
                if c == '"' && prev != '\\' {
                    in_str = false;
                }
                prev = c;
                continue;
            }
            match c {
                '"' => in_str = true,
                '(' => paren += 1,
                ')' => paren -= 1,
                '[' => brack += 1,
                ']' => brack -= 1,
                '{' => brace += 1,
                '}' => brace -= 1,
                _ => {}
            }
            assert!(
                paren >= 0 && brack >= 0 && brace >= 0,
                "unbalanced close in:\n{src}"
            );
            prev = c;
        }
        assert_eq!(paren, 0, "unbalanced parens:\n{src}");
        assert_eq!(brack, 0, "unbalanced brackets:\n{src}");
        assert_eq!(brace, 0, "unbalanced braces:\n{src}");
    }
}
