# `sky check --security`: the flows v0.35.8 still gets wrong (PR #570, cycle 2)

Type: fix

## Goal

PR #570 (cycle 1) fixed false flows of `sky check --security` on v0.35.6.
Before it merged, v0.35.8 (#569) rewrote the same analyser with its own
shaped values (`Val`), page rule and worklist, and fixed #564 and the
record-wide taint. This cycle ports to the v0.35.8 engine only what it still
gets wrong, and does not change its design. The test programs of cycle 1
showed nine wrong results on v0.35.8. Review of the new engine then found a
tenth: data lost at a flattened part.

Missed flows (true findings lost), the main risk:

1. A view with an open message type. An unannotated view or helper keeps
   `msg` as a type variable, so `msg_types` finds no page message type, and
   no constructor is a page constructor. A page flow through a helper is
   lost: a helper that maps over its handlers, a record builder, a wrapper
   (`page_constructors_through_helpers`).
2. A flattened part of a parameter. `Val::capped` (deeper than
   `MAX_SHAPE`), a list element, and the other places that flatten a tuple
   or a record keep a `Param(i, p)` origin in a `Flat` taint. A later field
   read steps into it as if the value were that part, and the caller's
   projection drops the data. Examples: `{ l1 = { l2 = { l3 = { l4 = { l5 =
   p } } } } }` then `.l1.l2.l3.l4.l5.key`, and a record in a list
   (`a_flattened_part_of_a_parameter_keeps_the_flow`).
3. A curried function or an accessor given to a container call. The
   default stdlib rule joins the argument shapes into the result, so a field
   that the unseen function moves is dropped at the next read
   (`List.foldl (\x -> \acc -> { acc | note = acc.key })`,
   `List.map2 setNote` with `setNote a = \b -> ...`)
   (`a_curried_function_through_a_container_keeps_the_flow`).
4. A partly applied stdlib function given as an argument does not get the
   data of the call that runs it
   (`a_partly_applied_function_gets_the_data_of_the_call`).
5. A project type named like a stdlib type (`type Attribute = Attribute
   String`) is taken as holding no text
   (`nested_recursive_and_shadowing_custom_types`).
6. A revealed secret as the message of an HMAC (`Crypto.hmacSha256 "k"
   secret`) is dropped: v0.35.8 lists `hmacSha256` and `hmacSha512` as
   whole-result digests. The coordinator decided under the owner's standing
   brief: an HMAC under a revealed key is not a secret (v0.35.8 keeps this,
   and a downstream app relies on it), but a secret as the message stays a
   finding.

False findings that remain:

7. A custom type of the project with no text (`type Role = Viewer | Admin`)
   carries text (`an_enumeration_does_not_carry_text`).
8. The search text of `String.replace` (a mask) is in the result
   (`a_mask_and_an_hmac_key_do_not_reveal_the_secret`).
9. A fold gives every parameter of its function the union of its
   arguments, so a mask over a list of secrets still holds them
   (`a_fold_follows_the_element_and_the_accumulator`).
10. The request parameter of a function given to a stdlib builder gets the
    data of every other argument (`App.withRequest onRequest app`)
    (`a_request_callback_does_not_take_the_app_taint`).

## Facts

- Base: main 1a456b32d (v0.35.8). `rust/crates/project/src/security/engine.rs`
  holds `Val` (Flat, Tuple, Record), `Origin = Src | Param(i, proj)`,
  `Proj { segs, no_secret }`, `step` (extends a parameter path on a field
  read of a `Flat` taint), `capped` (flattens past `MAX_SHAPE = 4` or
  `MAX_NODES`), `flat_into`, `msg_types` and `page_ctor` (a project
  constructor whose result type is a page message type), `stdlib_call`
  (result `join(values, results)` for every module, lambdas get `values`
  for every parameter, a partial's `extra` only reaches sinks), `DIGESTS`
  (whole-result `no_secret`, with `hmacSha256` and `hmacSha512`), and
  `carries` with `_ => true` for every type it does not name.
- The ten test programs above fail against that engine, with
  `CARGO_TARGET_DIR` shared, in a copy of main with the tests appended. The
  cycle-1 plan and its reviews are in the pull request history.
- The type world has every constructor scheme by def
  (`TyDb::type_world().ctors_by_def()`), and unannotated views keep `msg`
  as `Ty::Var` in `BodyTypes` (seen in a debug run of test 1).

## Design

1. Message types from commands too. `msg_types` also reads the message type
   of every `Cmd msg` and `Sub msg` the program builds: the update takes
   those with the page's messages, and an update's `Cmd.perform ... Saved`
   names the type where an unannotated view keeps `msg` open. It also
   records when a view type has a type variable as its message (`open`).
   Only when no message type is found anywhere and a view is open does
   `page_ctor` accept any constructor of the project. Stdlib constructors
   stay excluded, and a program with no page still has none. (A first form,
   "any project constructor whenever a view is open", made a false page
   source in the platform app: an i18n argument constructor.)
2. Frozen parts. A new origin `Whole(i, p)`: the data of part `p` of
   parameter `i`, somewhere inside the value. `flat_into` freezes every
   parameter origin that comes from inside a tuple or a record part.
   `step` leaves a `Whole` as it is. At a call, a `Whole` resolves to the
   argument's part, flattened and frozen again. `normalise` does not merge a
   `Whole` into a `Param`, and it widens more than `MAX_PARTS` parts of one
   parameter to `Whole(i, 0)`, not `Param(i, 0)` (a field read would step
   into that as if the value were the parameter). Sinks read a `Whole` like
   a `Param`.
3. Shapes at stdlib calls. A call keeps the shape of its data only when its
   module is a container module (`Task`, `Maybe`, `Result`, `List`,
   `Array`, `Dict`, `Set`, `Tuple`, and the bind line), and each function
   argument is a lambda or a project function whose parameter count is at
   least the arrows of its type there, and no value argument is a function
   value (an accessor, a local function). Otherwise the result is flat
   (decision 2 freezes its parts). The function arguments of a call outside
   those modules get the value arguments' data flat.
4. A partly applied function's `extra` data joins the value arguments, so
   its function arguments run with it and its result holds it.
5. Project custom types. A table of the custom types declared in the
   project (qualified names only, from `ctors_by_def`). `carries` reads it
   before the fixed names: such a type carries text only when a constructor
   payload does, with its type arguments put in. The same type again on the
   walk adds nothing; the same name at other arguments (a nested recursion)
   stops and carries. Stdlib types are not in the table, so an opaque one
   (`Secret`, `Decoder a`) still carries.
6. Secret-free arguments. A new catalogue list `SECRET_FREE_ARGS`: the
   secret text of `String.replace` argument 0 and of the key (argument 0)
   of `Crypto.hmacSha256` and `hmacSha512` is not in the result (the
   engine's `no_secret` on that argument only). `hmacSha256` and
   `hmacSha512` leave `DIGESTS`. The argument still reaches every sink.
   Untrusted data there stays.
7. Folds. A catalogue list `FOLDS` with the arity of the function
   (`List.foldl`, `List.foldr`, `Array.foldl`, `Array.foldr`: 2;
   `Dict.foldl`: 3). With a lambda or a project function of that arity, the
   element parameters get the collection's data flat, and the last gets the
   accumulator, which starts as `init` and joins each result until it stops
   changing (at most `MAX_VISITS` rounds; past that, all the data flat). A
   fold that builds an effect is an effect. Any other fold takes the default
   rule.
8. Request parameters of callbacks. A parameter of type `Request` of a
   function given to a stdlib call gets only the runtime request source
   (as today), not the other arguments' data, unless a value argument can
   hold a request (a type argument, a field, a tuple, a function type, a
   project union payload, an error type or an unknown type), or the function
   is a partial with `extra` data. A type variable cannot.
9. Tests: the ten programs above, in `security_rules.rs`, fail on main and
   pass on the branch. The v0.35.8 digest test changes one expectation: its
   `digestOf s = Crypto.hmacSha256 "salt" s` with a revealed secret as the
   message is now a finding (decision 6).
10. Docs: `docs/security/check-security.md` (sources, how data moves, what
    stops a flow) and a `CHANGELOG.md` `## Unreleased` section. No version
    bump and no tag.

## Risks and rollback

- Known gaps that stay (main has them too), recorded in the docs: a
  function inside a container value (`Maybe (a -> b)`) does not clear the
  shape; a page whose message type is never concrete, in a program with a
  `Cmd` of another project type, is not followed; a stdlib opaque type that
  held a `Request` would pass decision 8 (none does today).
- Missed flows. Decisions 1 to 4 only add data (more origins, or origins
  that no longer narrow). Decisions 5 to 8 remove data, each with a
  true-positive case in its test: a payload that holds text and an opaque
  stdlib type (5), the replacement and the HMAC message (6), folds of
  another arity stay on the default rule and a fold that appends the element
  is found (7), the model parameter of `onRequest` (8). The v0.35.8 tests
  (`security_rules`, `security_corpus`, `security_scale`) stay green, and
  the only changed expectation is decision 6.
- Precision. Decisions 2 and 3 make some values flat that v0.35.8 kept
  shaped: data in a list of records, past four levels, or through a
  non-container stdlib call. This can add findings downstream. The
  downstream comparison below measures it.
- Run time. `security_scale` keeps its time bound. The platform app is
  measured before and after.
- Rollback: revert the squash commit. Only the analyser, its tests and its
  docs change.

## Tests

In `rust/crates/project/tests/security_rules.rs`, appended after the v0.35.8
tests:

- `page_constructors_through_helpers` (1)
- `a_flattened_part_of_a_parameter_keeps_the_flow` (2)
- `a_curried_function_through_a_container_keeps_the_flow` (3)
- `a_partly_applied_function_gets_the_data_of_the_call` (4)
- `nested_recursive_and_shadowing_custom_types` (5)
- `a_mask_and_an_hmac_key_do_not_reveal_the_secret` (6, 8)
- `an_enumeration_does_not_carry_text` (7)
- `a_fold_follows_the_element_and_the_accumulator` (9)
- `a_request_callback_does_not_take_the_app_taint` (10)
- `many_parts_of_a_parameter_keep_the_flow` (2, the `MAX_PARTS` widening)
- `a_parameter_deeper_than_the_path_cap_keeps_the_flow` (a guard that
  passes on main and stays green)

## Done criteria

- `cd rust && cargo test -p project` and `cargo test -p sky --test
  check_security_flow` pass.
- The ten new defect tests (all of the list but the guard) fail with
  main's `rust/crates/project/src` and pass with the branch's: after the
  commit, `git checkout origin/main -- rust/crates/project/src`, run
  `cargo test -p project --test security_rules`, then
  `git checkout HEAD -- rust/crates/project/src`. The run is recorded.
- `cargo fmt --all -- --check`; `cargo clippy -p project --no-deps
  --all-targets 2>&1 | grep -c "src/security/\|tests/security_"` prints 0.
- `python3 -I piv.pyz validate` passes.
- Every check of the pull request is green at its head (`gh pr checks
  570`), and the release workflow dispatched on the branch is green for the
  same head.
- With a release build of the branch head and of main, on `git archive`
  copies: the #564 repro has 0 findings; no app (the CLI scanner, the platform app,
  the portal and its CLI, the scanner app, the standards repository,
  the compliance app at 431a151 after `sky install`) has a finding (file, line, rule)
  that main does not have, or each new one is in a table in the progress
  log (file, line, rule, why it is a true flow); the team kit holds no
  Sky program, so it is not measured; the platform app takes at most 1.5 times
  main's time and less than 4 GB. The numbers go in the progress log, with
  the binary's commit.

## Progress log

- 2027-01-01: cycle 2 planned on main 1a456b32d. The branch was rebuilt from
  main; the cycle-1 commits are replaced.
- 2027-01-01: design review cycle 2 round 1: CHANGES (one blocker: the
  `MAX_PARTS` widening to `Param(i, 0)` loses a flow). Fixed with
  `Whole(i, 0)` and `many_parts_of_a_parameter_keep_the_flow`, which fails
  without the fix. Decision 1 changed during the round after a downstream
  false page source; the plan now states the new rule.
- 2027-01-01: measured at b31d89bf2 (`sky v0.35.8 (b31d89bf2)`), against
  main built as `sky v0.35.8`:
  - Defect criterion: with main's `rust/crates/project/src`, the ten defect
    tests fail, and so does `a_digest_ends_the_taint_of_a_secret`, whose
    HMAC-message line now expects a finding (decision 6); 32 pass. With the
    branch's, 43 of 43 pass.
  - fmt passes. Clippy: one warning in the security files
    (`cloned_ref_to_slice_refs`), fixed in the next commit; then 0.
  - Downstream (`git archive` copies, local commits: portal d5e895e,
    scanner app d917dbd, standards repository 0f268fd, compliance app
    431a151 after `sky install`, platform app 29a4a41): the same findings as main in every
    app, none new and none gone. #564 repro 0. CLI scanner 1 with its
    suppression removed (the callback in a record field). Platform app 22
    findings, 43.1 s and 1.86 GB, against main 39.2 s and 1.78 GB.
- 2027-01-01: final review cycle 2 round 1: NOT DONE (CI pending). Its
  test notes, done after it: `an_open_view_with_no_known_message_type_keeps_page_data`
  (fails when the open fallback is off),
  `an_open_view_does_not_make_other_constructors_page_data` (fails with the
  first, wider fallback), and `an_accessor_through_a_container_keeps_the_flow`
  (fails when a function-typed value argument keeps the shape). A dead
  `results` variable in `stdlib_call` is removed.
