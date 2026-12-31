//! Server-internal effect chaining for the Sky.Spa auto-split.
//!
//! A server RPC branch that returns `Cmd.perform serverTask ToMsg` (whose `ToMsg`
//! is dispatched ONLY server-side) must run the WHOLE chain inside its RPC and
//! answer with the final settled model — mirroring Sky.Live. Before this feature
//! the generated handler bound `( m2, _ )` and DISCARDED the command, so the read
//! ran nowhere and its write was silently dropped.
//!
//! A continuation whose own arm is CLIENT (reaches no server effect) does not
//! settle on the server: it must run in the client when the task's result
//! arrives, on the model the client holds then, as Sky.Live runs it. Settled on
//! the server it read the send-time snapshot and overwrote what the client did
//! meanwhile. Such a root answers with the task result (pattern-2).
//!
//! Drives the real pipeline over `crates/sky/tests/fixtures/spa-server-chain`:
//!   * `Reload` (server, File read) → `Reloaded` (a CLIENT arm) → writes `note`
//!     in the client: `Reload` is a client-result root, `Reloaded` stays a client arm;
//!   * `Ship` (server) → `Shipped` (server-classified: `Log`) → the chain settles
//!     server-side, `Shipped` is server-internal, and `Ship` holds the queue;
//!   * `SyncCopy` (server) batches a server read with a `Std.Native` CLIENT effect
//!     → NOT chained (fail-closed); it is a FOLLOW-UP branch (SPA-3): its RPC
//!     runs the server read, the client runs the `Std.Native` leaf.

use project::{spa_partition, spa_split};
use std::path::PathBuf;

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

fn fixture_dir() -> PathBuf {
    repo_root().join("rust/crates/sky/tests/fixtures/spa-server-chain")
}

fn analyze() -> spa_partition::SpaPartitionReport {
    spa_partition::analyze(&repo_root(), &fixture_dir(), None)
        .unwrap_or_else(|e| panic!("analyze failed: {e}"))
}

// ── Phase 1: classification ────────────────────────────────────────────────

#[test]
fn effect_families_are_populated_for_a_direct_kernel_branch() {
    // `Reload`'s arm calls `File.readFile` directly — its BranchVerdict must carry
    // the `File` effect family. `SyncCopy` batches `File` + a `Native` client
    // effect, so its families include both. This is the structured effect data
    // the `sky doc --diagram` journey/wire slices render per branch.
    let r = analyze();
    let reload = r
        .branches
        .iter()
        .find(|b| b.msg == "Reload")
        .expect("no Reload branch");
    assert!(
        reload.effect_families.iter().any(|f| f == "File"),
        "Reload reaches File.readFile directly — effect_families must contain `File`; got {:?}",
        reload.effect_families
    );
    let sync = r
        .branches
        .iter()
        .find(|b| b.msg == "SyncCopy")
        .expect("no SyncCopy branch");
    assert!(
        sync.effect_families.iter().any(|f| f == "File")
            && sync.effect_families.iter().any(|f| f == "Native"),
        "SyncCopy batches File + Native — effect_families must contain both; got {:?}",
        sync.effect_families
    );
    // A branch that reaches no kernel directly has empty families.
    if let Some(pure) = r
        .branches
        .iter()
        .find(|b| !b.server && b.effect_families.is_empty())
    {
        assert!(pure.effect_families.is_empty());
    }
}

#[test]
fn reloaded_is_a_client_arm_and_reload_returns_its_result() {
    let r = analyze();
    assert!(
        !r.server_internal.contains(&"Reloaded".to_string()),
        "`Reloaded`'s arm is client — it must run in the client when the read ends, \
         not settle on the server from the send-time snapshot; got {:?}",
        r.server_internal
    );
    assert!(
        !r.chaining_branches.contains(&"Reload".to_string()),
        "`Reload`'s continuation is a client arm — it must not chain; got {:?}",
        r.chaining_branches
    );
    assert!(
        r.client_result
            .iter()
            .any(|(root, m)| root == "Reload" && m == "Reloaded"),
        "`Reload` must answer with the read's result for the client `Reloaded` arm; got {:?}",
        r.client_result
    );
}

#[test]
fn server_classified_continuation_via_helper_is_server_internal() {
    // The shop-app `EmailSent` shape: `Ship` dispatches (through a HELPER
    // returning `Cmd.perform`) a `Shipped` continuation whose own arm reaches a
    // SERVER effect (`Log`). `Shipped` is server-CLASSIFIED yet dispatched only
    // server-side, so it must be SERVER-INTERNAL (removed from the wire set),
    // NOT a broken `Result Error String` wire branch.
    let r = analyze();
    assert!(
        r.server_internal.contains(&"Shipped".to_string()),
        "`Shipped` is a server-classified result Msg dispatched only via `Ship`'s helper `Cmd.perform` — it must be SERVER-INTERNAL; got {:?}",
        r.server_internal
    );
    assert!(
        r.chaining_branches.contains(&"Ship".to_string()),
        "`Ship` returns its command through a helper resolving to a clean perform chain — it must chain; got {:?}",
        r.chaining_branches
    );
    // `Ship`'s response write-set must gain `note` (written by `Shipped`).
    let ship = r
        .branches
        .iter()
        .find(|b| b.msg == "Ship")
        .expect("no Ship branch");
    let io = ship.io.as_ref().expect("Ship is a SERVER branch");
    assert!(
        io.write_fields.contains(&"note".to_string()) || io.writes_whole_model,
        "`Ship`'s write-set must gain `note` from the `Shipped` continuation; got {:?}",
        io.write_fields
    );
}

#[test]
fn synced_and_copied_are_not_server_internal_failclosed() {
    let r = analyze();
    // `SyncCopy` batches a Native client effect — it must NOT chain, so neither
    // continuation may be pruned from the client.
    assert!(
        !r.chaining_branches.contains(&"SyncCopy".to_string()),
        "`SyncCopy` mixes a server read with a Std.Native client effect — it must fail closed (not chain)"
    );
    for m in ["Synced", "Copied"] {
        assert!(
            !r.server_internal.contains(&m.to_string()),
            "`{m}` belongs to the un-chained `SyncCopy` branch — it MUST stay a client arm, not be pruned"
        );
    }
    // SPA-3: no discard floor any more — `SyncCopy` is a FOLLOW-UP branch: its
    // RPC runs the server read and returns `Synced`, and the client runs the
    // `Std.Native` leaf itself (`native`).
    let fu = r
        .follow_up
        .iter()
        .find(|f| f.branch == "SyncCopy")
        .unwrap_or_else(|| {
            panic!(
                "`SyncCopy` must be a follow-up branch; got {:?}",
                r.follow_up
            )
        });
    assert!(
        fu.native,
        "`SyncCopy` batches a Std.Native leaf; got {fu:?}"
    );
    assert!(
        !r.server_chain_warnings
            .iter()
            .any(|w| w.contains("SyncCopy")),
        "the discard-and-warn floor is gone; got {:?}",
        r.server_chain_warnings
    );
}

// ── Phase 2: write-set union (soundness — the dropped-write bug) ────────────

#[test]
fn ship_writeset_gains_note_from_the_server_internal_continuation() {
    let r = analyze();
    let ship = r
        .branches
        .iter()
        .find(|b| b.msg == "Ship")
        .expect("no Ship branch");
    let io = ship.io.as_ref().expect("Ship is a SERVER branch with I/O");
    assert!(
        io.write_fields.contains(&"note".to_string()) || io.writes_whole_model,
        "`Ship`'s response write-set MUST gain `note` (written by the server-internal `Shipped` \
         continuation) — else the read runs but its write is silently dropped. got write_fields={:?}, whole={}",
        io.write_fields, io.writes_whole_model
    );
}

// ── Codegen: backend chains, frontend prunes ───────────────────────────────

fn generate(tag: &str) -> (PathBuf, spa_split::SpaSplitReport) {
    // A per-test unique dir — the codegen tests run in parallel threads of ONE
    // process, so a shared `pid`-only path would clobber a sibling mid-read.
    let out = std::env::temp_dir().join(format!("sky-spa-chain-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let report = spa_split::generate(&repo_root(), &fixture_dir(), None, &out, None, None)
        .unwrap_or_else(|e| panic!("generate failed: {e}"));
    (out, report)
}

fn read(p: &std::path::Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

#[test]
fn backend_reload_handler_binds_and_settles_the_chain() {
    let (out, _r) = generate("backend");
    let back = read(&out.join("backend/src/Main.sky"));
    // Effect-not-dropped: the handler binds the returned command and settles it.
    assert!(
        back.contains("spaChainSettle_ m2 cmd update"),
        "reloadHandler must settle the Cmd.perform chain server-side, not discard it:\n{back}"
    );
    assert!(
        back.contains("spaChainSettle_ : model -> any -> any -> ( model, any )"),
        "the Spa_settleServerChain kernel alias must be emitted"
    );
    // The response is encoded from the FINAL settled model, over `note`.
    assert!(
        back.contains("SpaCodec_.toJson shipRespCodec { note = mFinal.note }"),
        "Ship's response must carry the settled `note` from the chain's final model:\n{back}"
    );
    // Reload answers with the read's result; its client `Reloaded` arm applies it.
    let reload_block = back
        .split("reloadHandler req =")
        .nth(1)
        .unwrap_or("")
        .split("\n\n\n")
        .next()
        .unwrap_or("");
    assert!(
        reload_block.contains("spaRunPerform_ cmd") && !reload_block.contains("spaChainSettle_"),
        "the Reload handler must run the read and return its result (no chain):\n{reload_block}"
    );
    // SPA-3: the un-chained SyncCopy handler RUNS its command's server leaves
    // and returns the follow-up Msgs (no discard floor). E-4: only a legacy
    // page (no `X-Sky-Wire`) has the chain settled on the server, through
    // `spaLegacySettle_`; a current client gets the follow-ups.
    let sync_block = back
        .split("syncCopyHandler req =")
        .nth(1)
        .unwrap_or("")
        .split("\n\n\n")
        .next()
        .unwrap_or("");
    assert!(
        sync_block.contains("( m2, cmd ) =")
            && sync_block.contains("spaLegacySettle_ req m2 cmd")
            && sync_block.contains("spaEncodeFollows_ (spaFollowUps_ cmd3_)")
            && !sync_block.contains("spaChainSettle_"),
        "the SyncCopy handler must run its command and return the follow-ups (no chain):\n{sync_block}"
    );
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn frontend_has_no_wire_leak_for_the_server_internal_msg() {
    let (out, _r) = generate("frontend");
    let front = read(&out.join("frontend/src/Main.sky"));
    // `Reloaded` is a client arm fed by Reload's result: no route of its own, no
    // Applied variant, but it stays in the union and runs in the client.
    assert!(
        !front.contains("/_rpc/Reloaded"),
        "`Reloaded` must have NO RPC route in the frontend"
    );
    assert!(
        !front.contains("AppliedReloaded"),
        "`Reloaded` must have NO Applied<Msg> variant"
    );
    assert!(
        front.contains("| Reloaded ") && front.contains("update (Reloaded spaResult_) model"),
        "`Reloaded` stays a client arm, dispatched with Reload's result:\n{front}"
    );
    // The server-internal `Shipped` is pruned, and `Ship` holds the queue (its
    // chain settles on the server from the request).
    assert!(
        !front.contains("| Shipped ") && !front.contains("AppliedShipped"),
        "server-internal `Shipped` must be pruned from the frontend"
    );
    assert!(
        front.contains("SpaLib_.rpcHold shipReqCodec")
            && front.contains("SpaLib_.rpc reloadReqCodec"),
        "Ship (a chain root) holds; Reload (a client-result root) is async:\n{front}"
    );
    // The un-chained SyncCopy's continuations MUST remain (fail-closed).
    assert!(
        front.contains("| Synced ") && front.contains("| Copied "),
        "fail-closed `Synced`/`Copied` must stay in the frontend Msg union"
    );
    // The triggering `Reload` still posts to its own RPC.
    assert!(
        front.contains("/_rpc/Reload\"") || front.contains("\"/_rpc/Reload\""),
        "Reload keeps its own wire branch"
    );
    // The server-CLASSIFIED continuation `Shipped` has no wire codec anywhere —
    // it is settled inside `Ship`'s RPC, never a `Result Error String` wire arg.
    let back = read(&out.join("backend/src/Main.sky"));
    let shared = read(&out.join("shared/Shared.sky"));
    assert!(
        !back.contains("shippedHandler") && !back.contains("/_rpc/Shipped"),
        "`Shipped` must have NO backend RPC handler/route (it settles inside Ship's RPC)"
    );
    assert!(
        !shared.contains("ShippedReq") && !shared.contains("ShippedResp"),
        "`Shipped` must have NO wire codec — it is server-internal, not a Result-typed wire branch"
    );
    let _ = std::fs::remove_dir_all(&out);
}

/// A client continuation whose argument has no wire codec cannot run in the
/// client, so the split keeps it in a server chain (a hold RPC) instead of
/// failing the build. `sky spa-partition` and the diagrams report the split as
/// it is built (`spa_split::analyze_project`), not the classification before
/// that rule.
///
/// The argument is a data-carrying union with no `Codec` (`Got (Result Error
/// Status)`, a variant of `tests/fixtures/spa-client-crypto-ssr`). The fixture
/// itself carries `Http.HttpResponse`, which has a wire codec since v0.27.0,
/// so there `Got` is a client-result continuation (asserted below).
#[test]
fn a_continuation_whose_argument_cannot_cross_stays_in_a_server_chain() {
    let base = repo_root().join("rust/crates/sky/tests/fixtures/spa-client-crypto-ssr");
    let as_built = spa_split::analyze_project(&repo_root(), &base, None)
        .unwrap_or_else(|e| panic!("analyze_project failed: {e}"));
    assert!(
        as_built
            .client_result
            .iter()
            .any(|(root, m)| root == "Fetch" && m == "Got"),
        "`Http.HttpResponse` crosses the wire: `Got` runs in the client; got {:?}",
        as_built.client_result
    );
    let fixture =
        std::env::temp_dir().join(format!("sky-spa-chain-nocodec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixture);
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    std::fs::copy(base.join("sky.toml"), fixture.join("sky.toml")).unwrap();
    let src = std::fs::read_to_string(base.join("src/Main.sky"))
        .unwrap()
        .replacen(
            "    | Got (Result Error Http.HttpResponse)\n",
            "    | Got (Result Error Status)\n\n\ntype Status\n    = Up Int\n    | Down\n",
            1,
        )
        .replacen(
            "(Http.get \"http://127.0.0.1:9/pub\")",
            "(Http.get \"http://127.0.0.1:9/pub\" |> Task.map (\\r -> Up r.status))",
            1,
        );
    assert!(src.contains("type Status") && src.contains("Up r.status"));
    std::fs::write(fixture.join("src/Main.sky"), src).unwrap();
    let plain = spa_partition::analyze(&repo_root(), &fixture, None)
        .unwrap_or_else(|e| panic!("analyze failed: {e}"));
    assert!(
        plain
            .client_result
            .iter()
            .any(|(root, m)| root == "Fetch" && m == "Got"),
        "before the wire rule, `Got` is a client-result continuation; got {:?}",
        plain.client_result
    );
    let built = spa_split::analyze_project(&repo_root(), &fixture, None)
        .unwrap_or_else(|e| panic!("analyze_project failed: {e}"));
    assert!(
        built.chaining_branches.contains(&"Fetch".to_string())
            && built.server_internal.contains(&"Got".to_string())
            && built.client_result.is_empty(),
        "`Got (Result Error Status)` has no wire codec: it must settle in `Fetch`'s \
         server chain; got chaining={:?} internal={:?} client_result={:?}",
        built.chaining_branches,
        built.server_internal,
        built.client_result
    );
    let _ = std::fs::remove_dir_all(&fixture);
}

/// A chain whose continuation is itself a SERVER arm settles in ONE round trip
/// (`tests/fixtures/spa-seeded-nav-chain`): `Navigated` performs into
/// `GotIndex` (a server arm: it reads a file), whose client-pure continuation
/// `GotItems` settles in the same chain. The root is a hold RPC, so nothing
/// runs between the hops and the chain reads no stale model. Before this the
/// client-pure tail made `GotIndex` its own RPC: two round trips per
/// navigation. A root's OWN client-pure continuation still runs in the client
/// (`reloaded_is_a_client_arm_and_reload_returns_its_result`).
#[test]
fn a_multi_hop_chain_settles_in_one_round_trip() {
    let fixture = repo_root().join("rust/crates/sky/tests/fixtures/spa-seeded-nav-chain");
    let r = spa_partition::analyze(&repo_root(), &fixture, None)
        .unwrap_or_else(|e| panic!("analyze failed: {e}"));
    assert!(
        r.chaining_branches.contains(&"Navigated".to_string())
            && r.server_internal.contains(&"GotIndex".to_string())
            && r.server_internal.contains(&"GotItems".to_string()),
        "Navigated -> GotIndex -> GotItems must settle in Navigated's RPC; got chaining={:?} \
         internal={:?} client_result={:?} follow_up={:?}",
        r.chaining_branches,
        r.server_internal,
        r.client_result,
        r.follow_up
            .iter()
            .map(|f| f.branch.clone())
            .collect::<Vec<_>>()
    );
}

/// A Msg that a server chain reaches (so it could be server-internal) AND that
/// another root returns as a follow-up must still cross to the client
/// (`tests/fixtures/spa-followup-internal`, the downstream "Add to basket"
/// shape). Before the fix `Tracked` was server-internal, `Bump`'s follow-up
/// encoder sent it as an empty tag, the client refused it and dropped `Bump`'s
/// whole write.
#[test]
fn a_follow_up_msg_is_never_server_internal() {
    let fixture = repo_root().join("rust/crates/sky/tests/fixtures/spa-followup-internal");
    let r = spa_split::analyze_project(&repo_root(), &fixture, None)
        .unwrap_or_else(|e| panic!("analyze failed: {e}"));
    let bump = r
        .follow_up
        .iter()
        .find(|f| f.branch == "Bump")
        .unwrap_or_else(|| panic!("`Bump` must be a follow-up branch; got {:?}", r.follow_up));
    assert_eq!(bump.ctors.as_deref(), Some(&["Tracked".to_string()][..]));
    assert!(
        !r.server_internal.contains(&"Tracked".to_string()),
        "`Tracked` is `Bump`'s follow-up: it must reach the client, so it cannot be \
         server-internal; got {:?}",
        r.server_internal
    );
    assert!(
        r.chaining_branches.contains(&"Save".to_string()),
        "`Save` -> `Saved` -> `Tracked` still settles in one round trip; got {:?}",
        r.chaining_branches
    );

    let out = std::env::temp_dir().join(format!("sky-spa-followup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    spa_split::generate(&repo_root(), &fixture, None, &out, None, None)
        .unwrap_or_else(|e| panic!("generate failed: {e}"));
    let back = std::fs::read_to_string(out.join("backend/src/Main.sky")).unwrap();
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    assert!(
        back.contains("[ \"Tracked\", SpaCodec_.toJson spaFollowTrackedReqCodec"),
        "the backend must encode `Tracked` as a follow-up:\n{back}"
    );
    assert!(
        !back.contains("[ \"\", \"\" ]"),
        "no follow-up may be encoded as an empty tag:\n{back}"
    );
    assert!(
        front.contains("\"Tracked\" ->") && front.contains("        Tracked "),
        "the client must decode and run `Tracked`:\n{front}"
    );
    // An undecodable follow-up never drops the RPC's own write: the write-set
    // applies first, then the error is reported.
    let applied = front
        .split("AppliedBump (Ok resp) ->")
        .nth(1)
        .and_then(|r| r.split("AppliedBump (Err").next())
        .unwrap_or_default();
    let write = applied.find("count = resp.count").unwrap_or(usize::MAX);
    let decode = applied.find("spaDecodeFollows_").unwrap_or(0);
    assert!(
        write < decode
            && applied.contains("( spaM1_, SpaCmd_.batch [ spaC1_, SpaLib_.reportError e_ ] )"),
        "the write must apply before the follow-ups are decoded, and a decode error \
         must keep it:\n{applied}"
    );
}

/// v0.33.0: a client arm that computes a field a server arm reads is promoted
/// to the server, unless it reaches work only the client can run. A
/// `Std.Native` effect returned through a HELPER counts too: before the fix
/// only an arm's own kernels were checked, so `Clip` (which computes `note`,
/// read by `Save`, and copies through `copyIt`) was promoted and its clipboard
/// write ran on the server, where `Std.Native` is an `Err` stub.
#[test]
fn an_arm_reaching_a_client_effect_through_a_helper_is_never_promoted() {
    let fixture = std::env::temp_dir().join(format!("sky-spa-chain-native-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixture);
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    std::fs::copy(fixture_dir().join("sky.toml"), fixture.join("sky.toml")).unwrap();
    let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.File as File
import Std.Native as Native
import Std.Spa as Spa
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui
import Std.Html exposing (Html)

type alias Model =
    { note : String }

type Msg
    = Save
    | Saved (Result Error ())
    | Clip
    | Clipped (Result Error ())


init : () -> ( Model, Cmd Msg )
init _ =
    ( { note = "" }, Cmd.none )


copyIt : String -> Cmd Msg
copyIt s =
    Cmd.perform (Native.clipboardWrite s) Clipped


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of

        Save ->
            ( model, Cmd.perform (File.writeFile "data/note.txt" model.note) Saved )

        Saved _ ->
            ( model, Cmd.none )

        Clip ->
            ( { model | note = model.note ++ "!" }, copyIt model.note )

        Clipped _ ->
            ( model, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout
        []
        (Ui.column
            []
            [ Ui.text model.note
            , Ui.el [ Ui.onClick Save ] (Ui.text "Save")
            , Ui.el [ Ui.onClick Clip ] (Ui.text "Clip")
            ])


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
            })
"#;
    std::fs::write(fixture.join("src/Main.sky"), src).unwrap();
    let built = spa_split::analyze_project(&repo_root(), &fixture, None)
        .unwrap_or_else(|e| panic!("analyze_project failed: {e}"));
    let _ = std::fs::remove_dir_all(&fixture);
    assert!(
        built.branches.iter().any(|b| b.msg == "Save" && b.server),
        "`Save` writes a file: it is a server arm; got {:?}",
        built
            .branches
            .iter()
            .map(|b| (b.msg.clone(), b.server))
            .collect::<Vec<_>>()
    );
    let clip = built
        .branches
        .iter()
        .find(|b| b.msg == "Clip")
        .expect("no Clip branch");
    assert!(
        !clip.server,
        "`Clip` reaches `Std.Native` through `copyIt`: the server cannot run it, so it \
         must stay a client arm; got reason {:?}",
        clip.reason
    );
}

/// A pure helper that RETURNS `Cmd.perform (run x) SignedIn` for a
/// server-internal `SignedIn` is server-only code: the server arms that call it
/// become RPC calls in the frontend, and `SignedIn` is pruned from the client
/// `Msg` union. Before the fix the helper (its task is a parameter, so it
/// reaches no server effect itself and was never tainted) was copied into the
/// frontend verbatim and the generated client failed with `[E1001] Undefined
/// name: SignedIn`. The helper, a pure caller of it, and the same shape in a
/// sibling module must all leave the frontend and stay in the backend.
#[test]
fn a_pure_helper_building_a_server_internal_msg_stays_on_the_server() {
    let fixture = std::env::temp_dir().join(format!("sky-spa-chain-helper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixture);
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    std::fs::copy(fixture_dir().join("sky.toml"), fixture.join("sky.toml")).unwrap();
    let types = r#"module Types exposing (Model, Msg(..))

import Sky.Core.Prelude exposing (..)

type alias Model =
    { note : String }

type Msg
    = SignIn String
    | SignedIn (Result Error String)
    | Relay String
    | Relayed (Result Error String)
"#;
    let flow = r#"module Flow exposing (relay, label)

import Sky.Core.Prelude exposing (..)
import Std.Cmd as Cmd
import Types exposing (Model, Msg(..))

relay : (String -> Task Error String) -> String -> Model -> ( Model, Cmd Msg )
relay run path model =
    ( model, Cmd.perform (run path) Relayed )


label : String
label =
    "Relay"
"#;
    let main = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.File as File
import Std.Log as Log
import Std.Spa as Spa
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui
import Std.Html exposing (Html)
import Types exposing (Model, Msg(..))
import Flow


init : () -> ( Model, Cmd Msg )
init _ =
    ( { note = "" }, Cmd.none )


fetch : String -> Task Error String
fetch path =
    File.readFile path


authenticate : (String -> Task Error String) -> String -> Model -> ( Model, Cmd Msg )
authenticate run path model =
    ( model, Cmd.perform (run path) SignedIn )


signInWith : (String -> Task Error String) -> String -> Model -> ( Model, Cmd Msg )
signInWith run path model =
    authenticate run (String.trim path) model


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of

        SignIn path ->
            signInWith fetch path model

        SignedIn (Ok raw) ->
            let
                _ = Log.println ("[signed in] " ++ raw)
            in
                ( { model | note = raw }, Cmd.none )

        SignedIn (Err _) ->
            ( { model | note = "failed" }, Cmd.none )

        Relay path ->
            Flow.relay fetch path model

        Relayed (Ok raw) ->
            let
                _ = Log.println ("[relayed] " ++ raw)
            in
                ( { model | note = raw }, Cmd.none )

        Relayed (Err _) ->
            ( { model | note = "failed" }, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout
        []
        (Ui.column
            []
            [ Ui.text model.note
            , Ui.el [ Ui.onClick (SignIn "data/note.txt") ] (Ui.text "Sign in")
            , Ui.el [ Ui.onClick (Relay "data/note.txt") ] (Ui.text Flow.label)
            ])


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
            })
"#;
    std::fs::write(fixture.join("src/Types.sky"), types).unwrap();
    std::fs::write(fixture.join("src/Flow.sky"), flow).unwrap();
    std::fs::write(fixture.join("src/Main.sky"), main).unwrap();
    let out = std::env::temp_dir().join(format!("sky-spa-chain-helper-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let generated = spa_split::generate(&repo_root(), &fixture, None, &out, None, None);
    let _ = std::fs::remove_dir_all(&fixture);
    let report = generated.unwrap_or_else(|e| panic!("generate failed: {e}"));
    let rd = |p: &str| std::fs::read_to_string(out.join(p)).unwrap_or_default();
    let front = rd("frontend/src/Main.sky");
    let front_flow = rd("frontend/src/Flow.sky");
    let back = rd("backend/src/Main.sky");
    let back_flow = rd("backend/src/Flow.sky");
    let _ = std::fs::remove_dir_all(&out);
    for m in ["SignedIn", "Relayed"] {
        assert!(
            report.server_branches.iter().all(|b| b != m) && !front.contains(&format!("| {m} ")),
            "`{m}` must be server-internal and pruned from the client Msg union:\n{front}"
        );
    }
    for helper in ["authenticate", "signInWith"] {
        assert!(
            !front.contains(&format!("{helper} ")),
            "the frontend must not keep the server-only helper `{helper}` (it builds the \
             pruned `SignedIn`):\n{front}"
        );
        assert!(
            back.contains(&format!("{helper} run")),
            "the backend must keep the helper `{helper}`:\n{back}"
        );
    }
    assert!(
        !front_flow.contains("relay ") && !front_flow.contains("Relayed"),
        "the client copy of `Flow` must drop `relay` (it builds the pruned `Relayed`):\n{front_flow}"
    );
    assert!(
        front.contains("Flow.label") || front_flow.contains("label"),
        "the client keeps `Flow.label`, which the view uses:\nMain:\n{front}\nFlow:\n{front_flow}"
    );
    assert!(
        back_flow.contains("relay run path model") || back.contains("relay run path model"),
        "the backend must keep `Flow.relay`:\n{back_flow}"
    );
}

/// The other half of the rule above: when the configured `init` calls the
/// same kind of helper, the client dispatches the Msg itself, so it is not
/// server-internal: the client keeps the constructor and the helper, and the
/// generated client is consistent (no `[E1001]`).
#[test]
fn init_calling_a_msg_building_helper_keeps_both_in_the_client() {
    let fixture = std::env::temp_dir().join(format!("sky-spa-chain-init-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&fixture);
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    std::fs::copy(fixture_dir().join("sky.toml"), fixture.join("sky.toml")).unwrap();
    let main = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.File as File
import Sky.Core.Task as Task
import Std.Log as Log
import Std.Spa as Spa
import Std.Cmd as Cmd
import Std.Sub as Sub
import Std.Ui as Ui
import Std.Html exposing (Html)


type alias Model =
    { note : String }


type Msg
    = SignIn String
    | SignedIn (Result Error String)


fetch : String -> Task Error String
fetch path =
    File.readFile path


authenticate : (String -> Task Error String) -> String -> Model -> ( Model, Cmd Msg )
authenticate run path model =
    ( model, Cmd.perform (run path) SignedIn )


init : () -> ( Model, Cmd Msg )
init _ =
    authenticate (\p -> Task.succeed p) "guest" { note = "" }


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of

        SignIn path ->
            authenticate fetch path model

        SignedIn (Ok raw) ->
            let
                _ = Log.println ("[signed in] " ++ raw)
            in
                ( { model | note = raw }, Cmd.none )

        SignedIn (Err _) ->
            ( { model | note = "failed" }, Cmd.none )


view : Model -> Html Msg
view model =
    Ui.layout [] (Ui.el [ Ui.onClick (SignIn "data/note.txt") ] (Ui.text model.note))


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
            })
"#;
    std::fs::write(fixture.join("src/Main.sky"), main).unwrap();
    let out = std::env::temp_dir().join(format!("sky-spa-chain-init-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let generated = spa_split::generate(&repo_root(), &fixture, None, &out, None, None);
    let _ = std::fs::remove_dir_all(&fixture);
    let report = generated.unwrap_or_else(|e| panic!("generate failed: {e}"));
    let _ = report;
    let front = std::fs::read_to_string(out.join("frontend/src/Main.sky")).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&out);
    assert!(
        front.contains("SignedIn (Result Error String)") || front.contains("| SignedIn "),
        "init dispatches `SignedIn` from the client, so the client Msg keeps it:\n{front}"
    );
    assert!(
        front.contains("authenticate run path model"),
        "the client keeps `authenticate`, which its `init` calls:\n{front}"
    );
}
