//! Family L strata for the four v0.27.0 downstream round-3 defects.
//!
//! Each was "type-checks, then fails": three failed `go build` or the checker
//! on a well-typed program, one rejected a well-formed name. Each stratum's
//! pinned coordinate (`axes::pinned_coordinate`) is the downstream
//! reproduction's own axis assignment, so its distance-1 neighbourhood is the
//! set of combinations nobody had tried.
//!
//! Every expected value is chosen HERE, before any compiler runs (class V):
//! the payloads are `21` and `20`/`22`, so a correct program prints `42`
//! (and `42!` where a second type is involved).

use super::axes::{
    Assignment, ACC_POS, ANON_DEPTH, ANON_ROLE, AS_BINDER, EQ_CARRIER, EQ_PAIR, GA_PARAMS, GA_SITE,
    GA_SLOT, GFR_ANNOT, GFR_SITE, GFR_SLOT, LETREC_DEP, LETREC_GROUP, LETREC_SITE, LET_BINDING,
    LET_SITE, LET_USES, LIST_IMPORT, NESTED_PAYLOAD, QUAL_PATH, QUAL_USE, STEP_SITE, TASK_CALLEE,
    TASK_LINK, TASK_RESULT, UNION_REP,
};
use super::axes::{LB_ANNOT, LB_MONAD, LB_PATTERN, LB_POSITION};
use super::axes::{LTL_ANNOT, LTL_CAPTURE, LTL_SITE};
use super::gen::{Body, SURVIVOR, UPDATED};

// ---------------------------------------------------------------------------
// as_pattern_nesting
// ---------------------------------------------------------------------------

/// A `case` arm that matches a nested pattern inside a union payload, with an
/// `as` binding inside (`Wrap ((Ok req) as whole)`), outside
/// (`(Wrap (Ok req)) as whole`) or absent. The arm returns `req` plus a value
/// read back through the `as` binding, so the binding is not dead code: a
/// wrongly bound alias reads `0` (or fails to build) and the assertion goes red.
pub fn as_pattern_nesting(a: &Assignment) -> (Body, String) {
    let payload = a.get(NESTED_PAYLOAD);
    let (payload_ty, value, pat, other_arm, via_whole) = match payload {
        "result" => (
            "Result Error Int",
            "Ok 21",
            "Ok req",
            Some("Wrap (Err _) ->\n            0"),
            "Result.withDefault 0 whole",
        ),
        "maybe" => (
            "Maybe Int",
            "Just 21",
            "Just req",
            Some("Wrap Nothing ->\n            0"),
            "Maybe.withDefault 0 whole",
        ),
        "adt" => (
            "Probe",
            "Hit 21",
            "Hit req",
            Some("Wrap Miss ->\n            0"),
            "probeValue whole",
        ),
        "tuple" => ("( Int, Int )", "( 21, 0 )", "( req, _ )", None, "fst whole"),
        other => panic!("as_pattern_nesting: unknown payload {other:?}"),
    };
    let arm = match a.get(AS_BINDER) {
        "plain" => format!("Wrap ({pat}) ->\n            req + 21"),
        "as_inner" => format!("Wrap (({pat}) as whole) ->\n            req + {via_whole}"),
        "as_outer" => format!("(Wrap ({pat})) as whole ->\n            req + outerOf whole"),
        other => panic!("as_pattern_nesting: unknown binder {other:?}"),
    };
    let bag = a.get(UNION_REP) == "bag";
    let (keyed_ctor, keyed_arm, imports) = if bag {
        (
            "\n    | Keyed (Result Error Kx.SecretKey)",
            "\n\n        Keyed _ ->\n            0",
            "import Std.Crypto.Kx as Kx\n".to_string(),
        )
    } else {
        ("", "", String::new())
    };
    let other = other_arm
        .map(|o| format!("\n\n        {o}"))
        .unwrap_or_default();
    let decls = format!(
        "type Probe\n    = Hit Int\n    | Miss\n\n\n\
         type Msg\n    = Start\n    | Wrap ({payload_ty})\n    | Count Int{keyed_ctor}\n\n\n\
         probeValue : Probe -> Int\nprobeValue p =\n    case p of\n        Hit n ->\n            n\n\n        Miss ->\n            0\n\n\n\
         outerOf : Msg -> Int\nouterOf m =\n    case m of\n        Wrap _ ->\n            21\n\n        _ ->\n            0\n\n\n\
         describe : Msg -> Int\ndescribe msg =\n    case msg of\n        {arm}{other}\n\n        \
         Start ->\n            0\n\n        Count n ->\n            n{keyed_arm}\n"
    );
    let check = format!("String.fromInt (describe (Wrap ({value})))");
    (
        Body {
            imports,
            decls,
            check,
        },
        "42".to_string(),
    )
}

// ---------------------------------------------------------------------------
// task_slot
// ---------------------------------------------------------------------------

/// A Task-returning function called inside a `Task.andThen` chain whose next
/// link ignores the result — the slot inference leaves at `Task Error a` while
/// the function's Go type is `Task Error ()` / `Task Error Int`. The chain
/// computes `20 + 22` after the call, so a correct program prints `42`.
pub fn task_slot(a: &Assignment) -> (Body, String) {
    let unit = a.get(TASK_RESULT) == "unit";
    let res_ty = if unit { "()" } else { "Int" };
    let impl_body = if unit {
        "Task.succeed ()"
    } else {
        "Task.succeed n"
    };
    let fallback = if unit {
        "Task.succeed ()"
    } else {
        "Task.succeed 0"
    };
    // The record field's NAME differs by result type: batched cases share one
    // compilation, and two `{ step : … }` records with different field types
    // would make this stratum depend on the fieldset-collision class (which
    // `fieldset_collision` owns) instead of on the Task slot.
    let field = if unit { "step" } else { "stepInt" };
    let callee = a.get(TASK_CALLEE);
    let call = match callee {
        "param" | "lambda_arg" => "f c".to_string(),
        "record_field" => format!("h.{field} c"),
        "let_fn" => "g c".to_string(),
        other => panic!("task_slot: unknown callee {other:?}"),
    };
    let then = "Task.andThen (\\_ -> Task.succeed (c + 22))";
    let link = match a.get(TASK_LINK) {
        "middle" => format!("Task.succeed c |> Task.andThen (\\_ -> {call}) |> {then}"),
        "in_sequence" => format!("Task.sequence [ {call}, {call} ] |> {then}"),
        "on_error" => format!("{call} |> Task.onError (\\_ -> {fallback}) |> {then}"),
        "in_branch" => format!("(if c > 0 then {call} else {fallback}) |> {then}"),
        other => panic!("task_slot: unknown link {other:?}"),
    };
    let chain = format!(
        "Task.succeed 20\n        |> Task.andThen (\\c -> {link})\n        |> Task.map String.fromInt"
    );
    let (decls, arg) = match callee {
        "param" => (
            format!(
                "runWith : (Int -> Task Error {res_ty}) -> Task Error String\nrunWith f =\n    {chain}\n"
            ),
            format!(" (\\n -> {impl_body})"),
        ),
        "record_field" => (
            format!(
                "type alias Hooks =\n    {{ {field} : Int -> Task Error {res_ty} }}\n\n\n\
                 runWith : Hooks -> Task Error String\nrunWith h =\n    {chain}\n"
            ),
            format!(" {{ {field} = \\n -> {impl_body} }}"),
        ),
        "let_fn" => (
            format!(
                "runWith : Int -> Task Error String\nrunWith seed =\n    let\n        \
                 g n =\n            {impl_body}\n    in\n    {chain}\n"
            ),
            " 0".to_string(),
        ),
        "lambda_arg" => (
            format!(
                "runWith : (Int -> Task Error {res_ty}) -> Task Error String\nrunWith impl =\n    \
                 Task.succeed impl\n        |> Task.andThen\n            (\\f ->\n                \
                 {chain_inner}\n            )\n",
                chain_inner = chain.replace("\n        ", "\n                    ")
            ),
            format!(" (\\n -> {impl_body})"),
        ),
        other => panic!("task_slot: unknown callee {other:?}"),
    };
    let check = format!(
        "case Task.run (runWith{arg}) of\n        Ok s ->\n            s\n\n        Err _ ->\n            \"err\""
    );
    (
        Body {
            imports: "import Sky.Core.Task as Task\n".to_string(),
            decls,
            check,
        },
        "42".to_string(),
    )
}

// ---------------------------------------------------------------------------
// let_polymorphism
// ---------------------------------------------------------------------------

/// A let binding used at one type or at two. `one_type` always type-checked
/// and must keep building; `two_types` needs let-generalisation. The closure
/// form captures the outer `base = 22`, which stays monomorphic.
pub fn let_polymorphism(a: &Assignment) -> (Body, String) {
    let binding = a.get(LET_BINDING);
    let two = a.get(LET_USES) == "two_types";
    // The binding, at a 4-space-relative indent `{i}` / `{j}` filled per site.
    let bind = match binding {
        "function" => "pairUp x =\n{j}( x, x )",
        "lambda" => "pairUp =\n{j}\\x -> ( x, x )",
        "closure" => "pairUp x =\n{j}( x, base )",
        "value" => "none =\n{j}[]",
        other => panic!("let_polymorphism: unknown binding {other:?}"),
    };
    let total = "List.foldl (\\x acc -> x + acc) 0";
    let (usage, out) = match (binding, two) {
        ("function" | "lambda", false) => (
            "String.fromInt (fst (pairUp 20) + snd (pairUp 22))".to_string(),
            "42",
        ),
        ("function" | "lambda", true) => (
            "String.fromInt (fst (pairUp 42)) ++ fst (pairUp \"!\")".to_string(),
            "42!",
        ),
        ("closure", false) => (
            "String.fromInt (fst (pairUp 20) + snd (pairUp 0))".to_string(),
            "42",
        ),
        ("closure", true) => (
            "String.fromInt (fst (pairUp 20) + snd (pairUp \"s\")) ++ fst (pairUp \"!\")"
                .to_string(),
            "42!",
        ),
        ("value", false) => (format!("String.fromInt ({total} (20 :: 22 :: none))"), "42"),
        ("value", true) => (
            format!("String.fromInt ({total} (42 :: none)) ++ String.join \"\" (\"!\" :: none)"),
            "42!",
        ),
        other => panic!("let_polymorphism: unknown combination {other:?}"),
    };
    // A `let` block whose binders sit at `ind` spaces.
    let block = |ind: usize| -> String {
        let i = " ".repeat(ind);
        let j = " ".repeat(ind + 4);
        let o = " ".repeat(ind - 4);
        let b = bind.replace("{j}", &j);
        format!("let\n{i}base =\n{j}22\n\n{i}{b}\n{o}in\n{o}{usage}")
    };
    let check = match a.get(LET_SITE) {
        "in_def" => block(8),
        "in_case_branch" => format!(
            "case Just 0 of\n        Just _ ->\n            {}\n\n        Nothing ->\n            \"\"",
            block(16)
        ),
        "in_lambda" => format!(
            "let\n        run =\n            \\_ ->\n                {}\n    in\n    run ()",
            block(20)
        ),
        other => panic!("let_polymorphism: unknown site {other:?}"),
    };
    (
        Body {
            imports: String::new(),
            decls: String::new(),
            check,
        },
        out.to_string(),
    )
}

// ---------------------------------------------------------------------------
// qualified_field
// ---------------------------------------------------------------------------

/// `Module.value.field` on a real stdlib record value (`Std.App.webDefaults`,
/// whose `port` is `-1` and `csrf` is `True` by its documented defaults), under
/// three ways of naming the module. A stdlib module keeps the case batchable.
pub fn qualified_field(a: &Assignment) -> (Body, String) {
    let (imports, q) = match a.get(QUAL_PATH) {
        "alias" => ("import Std.App as App\n", "App"),
        "last_segment" => ("import Std.App\n", "App"),
        "short_alias" => ("import Std.App as A\n", "A"),
        other => panic!("qualified_field: unknown path {other:?}"),
    };
    // `port` is `-1`, so `43 + port` is the generator-chosen `42`; a wrong
    // field (or a zero value) reads anything else.
    let check = match a.get(QUAL_USE) {
        "arg" => format!("String.fromInt (add43 {q}.webDefaults.port)"),
        "operand" => format!("String.fromInt ({q}.webDefaults.port + 43)"),
        "pipeline" => format!("{q}.webDefaults.port |> add43 |> String.fromInt"),
        "in_lambda" => format!("(\\_ -> String.fromInt ({q}.webDefaults.port + 43)) ()"),
        "bool_field" => {
            format!("if {q}.webDefaults.csrf then\n        \"42\"\n\n    else\n        \"0\"")
        }
        other => panic!("qualified_field: unknown use {other:?}"),
    };
    let out = "42";
    (
        Body {
            imports: imports.to_string(),
            decls: "add43 : Int -> Int\nadd43 n =\n    n + 43\n".to_string(),
            check,
        },
        out.to_string(),
    )
}

// ---------------------------------------------------------------------------
// adt_equality (v0.27.7)
// ---------------------------------------------------------------------------

/// `==` and `/=` on two values of `type T = A | B | C Int | D Int`, bare or
/// nested in a record, a list, a `Maybe` or a tuple, with `T` sealed (one Go
/// struct per constructor) or on the `rt.SkyADT` bag (an extra constructor
/// whose payload has no static Go shape). Two values are equal exactly when
/// they have the same constructor and equal fields; the generator knows which
/// pairs those are. Each operator's answer prints as the generator literal 42
/// (True) or 7 (False), so the case prints `42/7` (`==` True, `/=` False) or
/// `7/42`.
pub fn adt_equality(a: &Assignment) -> (Body, String) {
    let (l, r, equal) = match a.get(EQ_PAIR) {
        "nullary_diff" => ("A", "B", false),
        "nullary_same" => ("A", "A", true),
        "fields_same" => ("(C 1)", "(C 1)", true),
        "fields_diff_payload" => ("(C 1)", "(C 2)", false),
        "fields_diff_ctor" => ("(C 1)", "(D 1)", false),
        "nullary_vs_fields" => ("A", "(C 0)", false),
        other => panic!("adt_equality: unknown pair {other:?}"),
    };
    let wrap = |v: &str| -> String {
        match a.get(EQ_CARRIER) {
            "bare" => v.to_string(),
            "in_record" => format!("{{ v = {v}, n = 1 }}"),
            "in_list" => format!("[ {v}, C 9 ]"),
            "in_maybe" => format!("Just {v}"),
            "in_tuple" => format!("( {v}, 1 )"),
            other => panic!("adt_equality: unknown carrier {other:?}"),
        }
    };
    let (lw, rw) = (wrap(l), wrap(r));
    let bag = a.get(UNION_REP) == "bag";
    // The bag needs a field type whose name two stdlib modules both define.
    // `Kx.PublicKey` (also `Sign.PublicKey`) does that and is not a secret:
    // a type that can hold a `Kx.SecretKey` is refused by `==` (E2018).
    let (keyed_ctor, imports) = if bag {
        (
            "\n    | Keyed (Result Error Kx.PublicKey)",
            "import Std.Crypto.Kx as Kx\n".to_string(),
        )
    } else {
        ("", String::new())
    };
    let decls = format!(
        "type T\n    = A\n    | B\n    | C Int\n    | D Int{keyed_ctor}\n\n\n\
         answer : Bool -> String\nanswer b =\n    if b then\n        \"{SURVIVOR}\"\n\n    else\n        \"{UPDATED}\"\n"
    );
    let check = format!("answer ({lw} == {rw}) ++ \"/\" ++ answer ({lw} /= {rw})");
    let out = if equal {
        format!("{SURVIVOR}/{UPDATED}")
    } else {
        format!("{UPDATED}/{SURVIVOR}")
    };
    (
        Body {
            imports,
            decls,
            check,
        },
        out,
    )
}

// ---------------------------------------------------------------------------
// lambda_record_param  (v0.27.14)
// ---------------------------------------------------------------------------

/// A two-param fold step where one param is an ANONYMOUS record and the other
/// a NAMED one. `anon_role = acc`: the list holds named `Item`s and the
/// accumulator is anonymous (the reported shape). `anon_role = elem`: the list
/// holds anonymous records and the accumulator is the named `Tally`.
///
/// The defect: a list combinator closure pins the param at the list element to
/// the list's Go element type, and the pin went to the first `struct{…}` param
/// whatever its position. A named element is not a `struct{…}`, so the
/// anonymous accumulator took the pin and was narrowed to `Item`: `sky check`
/// passed and `go build` failed on the accumulator's own fields. Each case
/// prints fields read back from the accumulator the fold built, so a param
/// narrowed to the wrong record cannot print the expected line.
pub fn lambda_record_param(a: &Assignment) -> (Body, String) {
    let anon_acc = match a.get(ANON_ROLE) {
        "acc" => true,
        "elem" => false,
        other => panic!("lambda_record_param: unknown anon_role {other:?}"),
    };
    let nested = match a.get(ANON_DEPTH) {
        "flat" => false,
        "nested" => true,
        other => panic!("lambda_record_param: unknown anon_depth {other:?}"),
    };
    // The answer is built from the two digits of 42, one per element, read
    // back in list order; the second number counts (or sums) the elements.
    let (decl, elem_ty, acc_ty, init, body, items, read, out) = match (anon_acc, nested) {
        (true, false) => (
            "type alias Item =\n    { path : String, label : String }\n",
            "Item",
            "{ seen : List String, n : Int }",
            "{ seen = [], n = 0 }",
            "{ seen = it.label :: acc.seen, n = acc.n + 1 }",
            "[ { path = \"p\", label = \"4\" }, { path = \"q\", label = \"2\" } ]",
            "String.join \"\" (List.reverse r.seen) ++ \"/\" ++ String.fromInt r.n",
            "42/2",
        ),
        (true, true) => (
            "type alias Item =\n    { path : String, label : String }\n",
            "Item",
            "{ inner : { seen : List String, n : Int }, last : String }",
            "{ inner = { seen = [], n = 0 }, last = \"\" }",
            "{ inner = { seen = it.label :: acc.inner.seen, n = acc.inner.n + 1 }, last = it.path }",
            "[ { path = \"p\", label = \"4\" }, { path = \"q\", label = \"2\" } ]",
            "String.join \"\" (List.reverse r.inner.seen) ++ \"/\" ++ String.fromInt r.inner.n ++ r.last",
            "42/2q",
        ),
        (false, false) => (
            "type alias Tally =\n    { seen : List String, n : Int }\n",
            "{ tag : String, w : Int }",
            "Tally",
            "{ seen = [], n = 0 }",
            "{ seen = it.tag :: acc.seen, n = acc.n + it.w }",
            "[ { tag = \"4\", w = 1 }, { tag = \"2\", w = 1 } ]",
            "String.join \"\" (List.reverse r.seen) ++ \"/\" ++ String.fromInt r.n",
            "42/2",
        ),
        (false, true) => (
            "type alias Tally =\n    { seen : List String, n : Int }\n",
            "{ meta : { tag : String }, w : Int }",
            "Tally",
            "{ seen = [], n = 0 }",
            "{ seen = it.meta.tag :: acc.seen, n = acc.n + it.w }",
            "[ { meta = { tag = \"4\" }, w = 1 }, { meta = { tag = \"2\" }, w = 1 } ]",
            "String.join \"\" (List.reverse r.seen) ++ \"/\" ++ String.fromInt r.n",
            "42/2",
        ),
    };
    // `second`: the kernel `List.foldl` (`\it acc -> …`). `first`: a local
    // fold whose step takes the accumulator first (`\acc it -> …`).
    let (fold, lam, fold_decl) = match a.get(ACC_POS) {
        "second" => ("List.foldl", "\\it acc ->", ""),
        "first" => (
            "foldAcc",
            "\\acc it ->",
            "foldAcc : (b -> a -> b) -> b -> List a -> b\nfoldAcc f z xs =\n    case xs of\n        [] ->\n            z\n\n        x :: rest ->\n            foldAcc f (f z x) rest\n\n\n",
        ),
        other => panic!("lambda_record_param: unknown acc_pos {other:?}"),
    };
    let fold_expr = match a.get(STEP_SITE) {
        "inline" => format!("{fold} ({lam} {body}) {init} xs"),
        "let_bound" => format!(
            "let\n        step =\n            {lam} {body}\n    in\n    {fold} step {init} xs"
        ),
        other => panic!("lambda_record_param: unknown step_site {other:?}"),
    };
    let decls = format!(
        "{decl}\n\n{fold_decl}collect : List {elem_ty} -> {acc_ty}\ncollect xs =\n    {fold_expr}\n"
    );
    let imports = match a.get(LIST_IMPORT) {
        "autoloaded" => String::new(),
        "explicit" => "import Sky.Core.List as List\n".to_string(),
        other => panic!("lambda_record_param: unknown list_import {other:?}"),
    };
    let check = format!("let\n        r =\n            collect {items}\n    in\n    {read}");
    (
        Body {
            imports,
            decls,
            check,
        },
        out.to_string(),
    )
}

// ---------------------------------------------------------------------------
// generic_alias_slot (v0.27.16)
// ---------------------------------------------------------------------------

/// A call to a polymorphic def that builds a parametric record alias (`act :
/// String -> msg -> Act msg`) lands in a slot that fixes the type parameter
/// (`Maybe (Act Sig)`). The def's Go return erases the parameter
/// (`Act_R[any]`, doc 14 R12) while the slot is `Act_R[Sig]`, and `Just` /
/// `Ok` / `Err` lowered their argument at `any` without narrowing it: `sky
/// check` passed, `go build` failed. Every case reads the label AND the
/// message back, so a value narrowed to the wrong type cannot print `42:Go`.
pub fn generic_alias_slot(a: &Assignment) -> (Body, String) {
    // The alias, its generic constructor, the slot type and a reader.
    let (alias, call, ty, read) = match a.get(GA_PARAMS) {
        "one" => (
            "type alias Act msg =\n    { label : String, onPress : msg }\n\n\n\
             act : String -> msg -> Act msg\nact label msg =\n    { label = label, onPress = msg }\n",
            "act \"42\" Go",
            "Act Sig",
            "readIt v =\n    v.label ++ \":\" ++ sigName v.onPress\n",
        ),
        "two" => (
            "type alias Duo a b =\n    { first : a, second : b }\n\n\n\
             duo : a -> b -> Duo a b\nduo a b =\n    { first = a, second = b }\n",
            "duo \"42\" Go",
            "Duo String Sig",
            "readIt v =\n    v.first ++ \":\" ++ sigName v.second\n",
        ),
        other => panic!("generic_alias_slot: unknown ga_params {other:?}"),
    };
    // The slot: a reader of the slot's type and the expression that fills it
    // (`{v}` stands for the call, inline or by name).
    let (slot_decl, slot_expr) = match a.get(GA_SLOT) {
        "just" => (
            format!("fromSlot : Maybe ({ty}) -> String\nfromSlot m =\n    case m of\n        Just v ->\n            readIt v\n\n        Nothing ->\n            \"none\"\n"),
            "fromSlot (Just ({v}))",
        ),
        "ok" => (
            format!("fromSlot : Result String ({ty}) -> String\nfromSlot r =\n    case r of\n        Ok v ->\n            readIt v\n\n        Err e ->\n            e\n"),
            "fromSlot (Ok ({v}))",
        ),
        "err" => (
            format!("fromSlot : Result ({ty}) Int -> String\nfromSlot r =\n    case r of\n        Ok _ ->\n            \"ok\"\n\n        Err v ->\n            readIt v\n"),
            "fromSlot (Err ({v}))",
        ),
        "adt" => (
            format!("type Box a\n    = Boxed a\n    | NoBox\n\n\nfromSlot : Box ({ty}) -> String\nfromSlot b =\n    case b of\n        Boxed v ->\n            readIt v\n\n        NoBox ->\n            \"none\"\n"),
            "fromSlot (Boxed ({v}))",
        ),
        "tuple" => (
            format!("fromSlot : ( {ty}, Int ) -> String\nfromSlot ( v, _ ) =\n    readIt v\n"),
            "fromSlot ( {v}, 1 )",
        ),
        "field" => (
            format!("fromSlot : {{ held : {ty} }} -> String\nfromSlot h =\n    readIt h.held\n"),
            "fromSlot { held = {v} }",
        ),
        "arg" => (String::new(), "readIt ({v})"),
        "list" => (
            format!("fromSlot : List ({ty}) -> String\nfromSlot xs =\n    String.join \",\" (List.map readIt xs)\n"),
            "fromSlot [ {v} ]",
        ),
        other => panic!("generic_alias_slot: unknown ga_slot {other:?}"),
    };
    let check = match a.get(GA_SITE) {
        "inline" => slot_expr.replace("{v}", call),
        "let_bound" => format!(
            "let\n        made =\n            {call}\n    in\n    {}",
            slot_expr.replace("{v}", "made")
        ),
        other => panic!("generic_alias_slot: unknown ga_site {other:?}"),
    };
    let decls = format!(
        "type Sig\n    = Go\n    | Halt\n\n\n\
         sigName : Sig -> String\nsigName s =\n    case s of\n        Go ->\n            \"Go\"\n\n        Halt ->\n            \"Halt\"\n\n\n\
         {alias}\n\nreadIt : {ty} -> String\n{read}\n\n{slot_decl}"
    );
    (
        Body {
            imports: "import Sky.Core.String as String\nimport Sky.Core.List as List\n".to_string(),
            decls,
            check,
        },
        "42:Go".to_string(),
    )
}

// ---------------------------------------------------------------------------
// let_mutual_recursion (v0.29.0)
// ---------------------------------------------------------------------------

/// Local functions of one `let` that call each other in a ring (`walk` calls
/// `hop`, `hop` calls `skip`, `skip` calls `walk`), one, two or three of them,
/// with an optional plain binding the group reads (`step`, written after the
/// group) or that calls the group (`total`, written before it). Each member
/// returns its own base (`walk` 0, `hop` 10, `skip` 100) at `n <= 0` and adds
/// one per call, so `walk SURVIVOR` (42 calls) is the base of the member the
/// ring stops on (`42 mod size`, always `walk`) plus 42: `42` for every size. A
/// ring that called the wrong member would stop on `hop` or `skip` and print
/// 52 or 142. Two members failed `go build` with `undefined: hop_N` before
/// v0.29.0.
pub fn let_mutual_recursion(a: &Assignment) -> (Body, String) {
    let size = match a.get(LETREC_GROUP) {
        "self" => 1,
        "two" => 2,
        "three" => 3,
        other => panic!("let_mutual_recursion: unknown group {other:?}"),
    };
    let dep = a.get(LETREC_DEP);
    let names = ["walk", "hop", "skip"];
    let bases = [0, 10, 100];
    let step = if dep == "before" { "step" } else { "1" };
    let start = SURVIVOR;
    let expected = (bases[(start as usize) % size] + start).to_string();
    let usage = if dep == "after" {
        "String.fromInt total".to_string()
    } else {
        format!("String.fromInt (walk {start})")
    };
    // The `let` binders at `ind` spaces, then `in` and `body` at `ind - 4`.
    let block = |ind: usize, body: &str| -> String {
        let i = " ".repeat(ind);
        let j = " ".repeat(ind + 4);
        let k = " ".repeat(ind + 8);
        let o = " ".repeat(ind - 4);
        let mut binders: Vec<String> = Vec::new();
        if dep == "after" {
            binders.push(format!("total =\n{j}walk {start}"));
        }
        for m in 0..size {
            binders.push(format!(
                "{f} n =\n{j}if n <= 0 then\n{k}{base}\n\n{j}else\n{k}{next} (n - {step}) + 1",
                f = names[m],
                base = bases[m],
                next = names[(m + 1) % size],
            ));
        }
        if dep == "before" {
            binders.push(format!("step =\n{j}1"));
        }
        let joined = binders
            .iter()
            .map(|b| format!("{i}{b}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        format!("let\n{joined}\n{o}in\n{o}{body}")
    };
    let (decls, check) = match a.get(LETREC_SITE) {
        "in_def" => (String::new(), block(8, &usage)),
        "in_case_branch" => (
            String::new(),
            format!(
                "case Just 0 of\n        Just _ ->\n            {}\n\n        Nothing ->\n            \"\"",
                block(16, &usage)
            ),
        ),
        "in_lambda" => (
            String::new(),
            format!(
                "let\n        run =\n            \\_ ->\n                {}\n    in\n    run ()",
                block(20, &usage)
            ),
        ),
        // A tail-recursive function whose `else` holds the `let`: one round,
        // so the result is `usage` once.
        "tail_loop" => (
            format!(
                "loop : String -> Int -> String\nloop acc k =\n    if k <= 0 then\n        acc\n\n    else\n        {}\n",
                block(12, &format!("loop (acc ++ {usage}) (k - 1)"))
            ),
            "loop \"\" 1".to_string(),
        ),
        other => panic!("let_mutual_recursion: unknown site {other:?}"),
    };
    (
        Body {
            imports: String::new(),
            decls,
            check,
        },
        expected,
    )
}

// ---------------------------------------------------------------------------
// let_tail_loop (v0.34.4)
// ---------------------------------------------------------------------------

/// The steps every `let_tail_loop` case runs: far past the depth a Go call
/// per step reaches before RecursionLimit, and still well under a second.
const LTL_STEPS: i64 = 10_000_000;

/// A local function `go i acc` that counts `i` down to 0 with one tail
/// self-call per step, written at four sites. `go` returns `acc` (one per
/// step, so `LTL_STEPS`, from a start of `SURVIVOR`) plus, for `outer`, the
/// parameter of the enclosing function it captures (`LTL_STEPS` again):
/// `10000042` or `20000042`. Before
/// v0.34.4 each step was a Go call and the run ended in RecursionLimit.
pub fn let_tail_loop(a: &Assignment) -> (Body, String) {
    let annotated = a.get(LTL_ANNOT) == "annotated";
    let outer = a.get(LTL_CAPTURE) == "outer";
    let steps = LTL_STEPS;
    // The accumulator starts at `SURVIVOR`, so the answer rests on a
    // generator-chosen literal: a loop that dropped or re-read its start
    // value would not print it.
    let expected = (SURVIVOR + if outer { 2 * steps } else { steps }).to_string();
    // `go` at `ind` spaces, reading `cap` (the enclosing parameter) when the
    // case captures, then the `in` line and `go <cap> 0` at `ind - 4`.
    let go = |ind: usize, cap: &str| -> String {
        let i = " ".repeat(ind);
        let j = " ".repeat(ind + 4);
        let k = " ".repeat(ind + 8);
        let o = " ".repeat(ind - 4);
        let anno = if annotated {
            format!("{i}go : Int -> Int -> Int\n")
        } else {
            String::new()
        };
        let base = if outer {
            format!("acc + {cap}")
        } else {
            "acc".to_string()
        };
        format!(
            "let\n{anno}{i}go i acc =\n{j}if i <= 0 then\n{k}{base}\n\n{j}else\n{k}go (i - 1) (acc + 1)\n{o}in\n{o}go {cap} {SURVIVOR}"
        )
    };
    let sig = |line: &str| -> String {
        if annotated {
            format!("{line}\n")
        } else {
            String::new()
        }
    };
    let decls = match a.get(LTL_SITE) {
        "in_def" => format!("{}run n =\n    {}\n", sig("run : Int -> Int"), go(8, "n")),
        "nested" => format!(
            "{}run n =\n    let\n{}        outer m =\n            {}\n    in\n    outer n\n",
            sig("run : Int -> Int"),
            if annotated {
                "        outer : Int -> Int\n"
            } else {
                ""
            },
            go(16, "m"),
        ),
        "in_lambda" => format!(
            "{}run n =\n    let\n        f =\n            \\m ->\n                {}\n    in\n    f n\n",
            sig("run : Int -> Int"),
            go(20, "m"),
        ),
        // The local loop sits in the `else` of a top-level loop and reads
        // the top-level loop's own parameter `n`: one round of the outer loop.
        "tail_loop" => format!(
            "{}loop k n total =\n    if k <= 0 then\n        total\n\n    else\n        {}\n\n\n{}run n =\n    loop 1 n 0\n",
            sig("loop : Int -> Int -> Int -> Int"),
            go(12, "n").replace(
                &format!("go n {SURVIVOR}"),
                &format!("loop (k - 1) n (total + go n {SURVIVOR})"),
            ),
            sig("run : Int -> Int"),
        ),
        other => panic!("let_tail_loop: unknown site {other:?}"),
    };
    (
        Body {
            imports: String::new(),
            decls,
            check: format!("String.fromInt (run {steps})"),
        },
        expected,
    )
}

// ---------------------------------------------------------------------------
// generic_fn_record_slot (v0.29.6)
// ---------------------------------------------------------------------------

/// A record literal of FUNCTIONS that builds a parametric record alias
/// (`Wiring model = { restore : String -> Maybe model, persist : model ->
/// String }`) lands in a slot: a builtin container, a user ADT, a tuple, a
/// record field, a list literal or a cons. It is written in the body of a
/// polymorphic def, in a record update of a polymorphic holder (the reported
/// shape: `{ cfg | wiring = Just { restore = r, persist = p } }`), or at
/// `Wiring Int`. The record update built the literal as the all-`any` struct
/// and handed it to `rt.Just[Main_Wiring_R[any]]`: `sky check` passed and `go
/// build` failed. Every case calls BOTH functions read back from the slot
/// (`persist 41`, `restore "7"`), so a dropped or swapped field cannot print
/// `41/7`; the holder starts with a different wiring (`0/none`), so an update
/// that did not land cannot print it either.
pub fn generic_fn_record_slot(a: &Assignment) -> (Body, String) {
    let annotated = match a.get(GFR_ANNOT) {
        "annotated" => true,
        "unannotated" => false,
        other => panic!("generic_fn_record_slot: unknown gfr_annot {other:?}"),
    };
    // The slot type (`{w}` stands for the record type), the expression that
    // fills it (`{v}` stands for the literal) and the reader's body.
    let (slot_ty, slot_expr, read) = match a.get(GFR_SLOT) {
        "just" => (
            "Maybe ({w})",
            "Just {v}",
            "case s of\n        Just w ->\n            useW w\n\n        Nothing ->\n            \"none\"",
        ),
        "ok" => (
            "Result String ({w})",
            "Ok {v}",
            "case s of\n        Ok w ->\n            useW w\n\n        Err e ->\n            e",
        ),
        "err" => (
            "Result ({w}) Int",
            "Err {v}",
            "case s of\n        Ok _ ->\n            \"ok\"\n\n        Err w ->\n            useW w",
        ),
        "adt" => (
            "Box ({w})",
            "Boxed {v}",
            "case s of\n        Boxed w ->\n            useW w\n\n        NoBox ->\n            \"none\"",
        ),
        "tuple" => ("( {w}, Int )", "( {v}, 1 )", "useW (Tuple.first s)"),
        "field" => ("{ held : {w} }", "{ held = {v} }", "useW s.held"),
        "list" => (
            "List ({w})",
            "[ {v} ]",
            "String.join \",\" (List.map useW s)",
        ),
        "cons" => (
            "List ({w})",
            "{v} :: []",
            "String.join \",\" (List.map useW s)",
        ),
        other => panic!("generic_fn_record_slot: unknown gfr_slot {other:?}"),
    };
    let ty_at = |w: &str| slot_ty.replace("{w}", w);
    let expr_of = |v: &str| slot_expr.replace("{v}", v);
    let poly_lit = "{ restore = r, persist = p }";
    let int_lit = "{ restore = String.toInt, persist = String.fromInt }";
    // The holder's starting wiring, which the update must replace.
    let first_lit = "{ restore = \\_ -> Nothing, persist = \\_ -> \"0\" }";
    let sig = |line: String| if annotated { line } else { String::new() };
    let (site_decls, check) = match a.get(GFR_SITE) {
        "poly_def" => (
            format!(
                "{}make p r =\n    {}\n",
                sig(format!(
                    "make : (model -> String) -> (String -> Maybe model) -> {}\n",
                    ty_at("Wiring model")
                )),
                expr_of(poly_lit)
            ),
            "fromSlot (make String.fromInt String.toInt)".to_string(),
        ),
        "poly_update" => (
            format!(
                "type alias Holder model =\n    {{ name : String, slot : {} }}\n\n\n\
                 {}withIt p r h =\n    {{ h | slot = {} }}\n",
                ty_at("Wiring model"),
                sig(format!(
                    "withIt : (model -> String) -> (String -> Maybe model) -> Holder model -> Holder model\n"
                )),
                expr_of(poly_lit)
            ),
            format!(
                "fromSlot (withIt String.fromInt String.toInt {{ name = \"h\", slot = {} }}).slot",
                expr_of(first_lit)
            ),
        ),
        "concrete" => (
            format!(
                "{}made =\n    {}\n",
                sig(format!("made : {}\n", ty_at("Wiring Int"))),
                expr_of(int_lit)
            ),
            "fromSlot made".to_string(),
        ),
        other => panic!("generic_fn_record_slot: unknown gfr_site {other:?}"),
    };
    let decls = format!(
        "type alias Wiring model =\n    {{ restore : String -> Maybe model\n    , persist : model -> String\n    }}\n\n\n\
         type Box a\n    = Boxed a\n    | NoBox\n\n\n\
         useW : Wiring Int -> String\nuseW w =\n    w.persist 41\n        ++ \"/\"\n        ++ (case w.restore \"7\" of\n                Just n ->\n                    String.fromInt n\n\n                Nothing ->\n                    \"none\"\n           )\n\n\n\
         fromSlot : {} -> String\nfromSlot s =\n    {read}\n\n\n{site_decls}",
        ty_at("Wiring Int")
    );
    (
        Body {
            imports: "import Sky.Core.String as String\nimport Sky.Core.List as List\nimport Sky.Core.Tuple as Tuple\n"
                .to_string(),
            decls,
            check,
        },
        "41/7".to_string(),
    )
}

// ---------------------------------------------------------------------------
// let_bind (v0.32.0)
// ---------------------------------------------------------------------------

/// A bind line `p <- e` among the `=` lines of one `let` block (#342). The
/// block is `lo = 10`, `hi = lo + 1` and the bind line, in the order the
/// position axis picks, and its `in` body wraps `lo + hi + bound` in the
/// type's own constructor. The bind line gives 21 through its pattern (a
/// name `n`, a tuple or record of `20` and `1`, or `_` with a literal `21`
/// in the body), so a correct program prints `42`. A bind line that chained
/// the wrong `andThen`, dropped a segment, or bound the pattern wrongly
/// fails to build or prints another number. `hi` reads `lo` across the
/// split when the bind line is in the middle, which is legal: a later
/// segment sees the earlier ones.
pub fn let_bind(a: &Assignment) -> (Body, String) {
    let (ty, pure, run) = match a.get(LB_MONAD) {
        "task" => ("Task Error Int", "Task.succeed", "showR (Task.run block)"),
        "result" => ("Result Error Int", "Ok", "showR block"),
        "maybe" => ("Maybe Int", "Just", "showM block"),
        "decoder" => (
            "Decode.Decoder Int",
            "Decode.succeed",
            "showR (Decode.decodeString block \"null\")",
        ),
        other => panic!("let_bind: unknown lb_monad {other:?}"),
    };
    let (bind, bound) = match a.get(LB_PATTERN) {
        "name" => (format!("n <- {pure} 21"), "n"),
        "tuple" => (format!("( n, m ) <- {pure} ( 20, 1 )"), "(n + m)"),
        "record" => (
            format!("{{ n, m }} <- {pure} {{ n = 20, m = 1 }}"),
            "(n + m)",
        ),
        "wild" => (format!("_ <- {pure} 99"), "21"),
        other => panic!("let_bind: unknown lb_pattern {other:?}"),
    };
    let lo = "lo = 10".to_string();
    let hi = "hi = lo + 1".to_string();
    let lines = match a.get(LB_POSITION) {
        "first" => [bind, lo, hi],
        "middle" => [lo, bind, hi],
        "last" => [lo, hi, bind],
        other => panic!("let_bind: unknown lb_position {other:?}"),
    };
    let sig = match a.get(LB_ANNOT) {
        "annotated" => format!("block : {ty}\n"),
        "unannotated" => String::new(),
        other => panic!("let_bind: unknown lb_annot {other:?}"),
    };
    let block_lines = lines
        .iter()
        .map(|l| format!("        {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let decls = format!(
        "showR : Result e Int -> String\nshowR r =\n    case r of\n        Ok v ->\n            String.fromInt v\n\n        Err _ ->\n            \"err\"\n\n\n\
         showM : Maybe Int -> String\nshowM m =\n    case m of\n        Just v ->\n            String.fromInt v\n\n        Nothing ->\n            \"nothing\"\n\n\n\
         {sig}block =\n    let\n{block_lines}\n    in\n    {pure} (lo + hi + {bound})\n"
    );
    (
        Body {
            imports: "import Sky.Core.Error exposing (Error)\nimport Sky.Core.Json.Decode as Decode\nimport Sky.Core.String as String\nimport Sky.Core.Task as Task\n"
                .to_string(),
            decls,
            check: run.to_string(),
        },
        "42".to_string(),
    )
}
