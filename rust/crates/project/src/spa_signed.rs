//! v0.33.0 P1: Sky.Spa signed values (docs/skyspa/auto-split.md §30).
//!
//! A model field a server arm reads arrives from the client's request. The
//! trust report's classifier (`spa_trust::classify`) marks a field `Signed`
//! when every writer is server code, or a client arm that stores a server
//! value as is. For such a field the server can vouch for every value the
//! client may hold: it sent each one. This module decides which `Signed`
//! fields the backend ENFORCES, gives each a source id, and renders the
//! generated code that tags the values the server sends and checks the
//! values it receives (the runtime half is `runtime-go/rt/spa_trust.go`).
//!
//! A field is enforced only when the server can tag every value the client
//! can come to hold in it:
//!
//! * a value a server arm writes rides the answer's write set: the answer
//!   tags it;
//! * a value `init` gives (or the server render settles) is tagged in the
//!   page seed;
//! * a value a client arm stores from a follow-up Msg, the init RPC's Msgs or
//!   a server task's result is tagged in that answer, when the arm has the
//!   exact shape `Ctor pat -> ( { model | f = x, … }, cmd )` with `x` a name
//!   the pattern binds (the server then evaluates the same pattern on the Msg
//!   it sends: [`SignedPlan::follow_tags_fn`]);
//! * a server-internal continuation (a chain the server settles) writes the
//!   answer's write set: the answer tags it.
//!
//! * a value a client arm stores from a Msg a topic push builds is tagged in
//!   the push frame's `id:` line, with the same arm shape (v0.33.0 P3).
//!
//! Any other writer (a `withRequest` continuation, a client effect, an arm of
//! another shape, `update` outside the entry module) leaves the field
//! unenforced in this release, named in the trust report with the reason,
//! and accepted as before.

use crate::spa_partition::SpaPartitionReport;
use crate::spa_trust::{Classes, InputClass};
use std::collections::{BTreeMap, BTreeSet};

/// The signed values of one app.
#[derive(Clone, Debug, Default)]
pub(crate) struct SignedPlan {
    /// Enforced field name to its source id (1-based, model order).
    pub fields: BTreeMap<String, u16>,
    /// Signed fields read on the server that are not enforced, with why.
    pub not_enforced: Vec<(String, String)>,
    /// The storer arms the follow-up tag function evaluates, in `update`
    /// order: the arm's pattern, and per enforced field it stores, the name.
    /// Arms of the same constructors that store nothing are kept (as `[]`) so
    /// the first matching arm is the client's.
    pub storer_arms: Vec<(String, Vec<(u16, String)>)>,
    /// `true` when every Msg constructor has an arm in `storer_arms` (no
    /// catch-all is needed).
    pub storers_exhaustive: bool,
    /// v0.33.0 P2: the server Msgs nothing in the app builds. The backend
    /// refuses each with 400 and runs no arm (the client never sends one).
    pub unrendered: BTreeSet<String>,
    /// v0.33.0 P2: the Msg arguments a membership witness checks (the view
    /// copies each out of an element of an enforced signed list).
    pub members: Vec<Member>,
    /// v0.33.0 P2: the Msg arguments the view builds only from a part of
    /// their type's literals (`Pick Home`, `Pick Help` of `Home | Help |
    /// Admin`). The backend refuses any other value (400).
    pub literal_sets: Vec<LiteralSet>,
    /// v0.33.0 P3: the server Msgs only a `Sub.every` / `Sub.everyWithTime`
    /// tick builds. The server limits their spacing per page and replaces a
    /// tick time argument with its own clock.
    pub ticks: Vec<TickRoute>,
}

/// v0.33.0 P3: a server Msg only a tick builds (auto-split §30).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TickRoute {
    pub ctor: String,
    /// The least time (ms) the server accepts between two of these Msgs
    /// from one page: half the smallest interval, or [`TICK_FLOOR_MS`] when
    /// an interval is not a literal.
    pub spacing_ms: i64,
    /// The Msg argument binders that hold the tick time as is
    /// (`Sub.everyWithTime ms Tick`): the server puts its own clock there.
    pub clock_binders: Vec<String>,
}

/// The spacing of a tick whose interval is not a literal.
pub(crate) const TICK_FLOOR_MS: i64 = 50;

/// The server Msgs only ticks build, with their spacing and the arguments
/// that hold the tick time. A Msg any other place builds (a button, an arm, a
/// helper outside the view) is not limited: a click must not wait for a tick.
pub(crate) fn ticks(
    report: &SpaPartitionReport,
    classes: &Classes,
    built: &BTreeMap<String, BTreeSet<base::DefId>>,
) -> Vec<TickRoute> {
    let p = &report.provenance;
    let server: BTreeSet<String> = report
        .branches
        .iter()
        .filter(|b| b.server)
        .map(|b| tail(b.msg.split_whitespace().next().unwrap_or(&b.msg)))
        .collect();
    let mut out = Vec::new();
    for (ctor, t) in &p.tick_ctors {
        if !server.contains(ctor) {
            continue;
        }
        let Some(sites) = p.sites.get(ctor) else {
            continue;
        };
        let only_view = built
            .get(ctor)
            .is_some_and(|ds| !ds.is_empty() && ds.iter().all(|d| p.view_defs.contains(d)));
        if !only_view || t.count == 0 || t.count != sites.len() {
            continue;
        }
        let spacing_ms = match t.min_ms {
            Some(ms) if t.literal && ms > 0 => (ms / 2).max(1),
            _ => TICK_FLOOR_MS,
        };
        let tick_root = crate::spa_trust::Root::Event(crate::spa_trust::EventKind::Tick);
        let clock_binders: Vec<String> = classes
            .args
            .iter()
            .filter(|a| &a.ctor == ctor && a.names.len() == 1)
            .filter(|a| {
                sites.iter().all(|site| {
                    site.get(a.pos).is_some_and(|v| {
                        v.lits.is_empty()
                            && !v.carry
                            && !v.computed
                            && v.opaque.is_none()
                            && v.roots.len() == 1
                            && v.roots.contains(&tick_root)
                    })
                })
            })
            .map(|a| a.names[0].clone())
            .collect();
        out.push(TickRoute {
            ctor: ctor.clone(),
            spacing_ms,
            clock_binders,
        });
    }
    out
}

/// The kernels of the tick checks (auto-split §30, runtime-go/rt/spa_tick_server.go).
pub(crate) const TICK_KERNELS: &str = "\
-- Sky.Spa ticks (docs/skyspa/auto-split.md §30): a server Msg only a tick\n\
-- builds is limited in spacing per page, and a tick time is the server's.\n\
spaTrustTick_ : SpaServer_.Request -> String -> Int -> Result SpaServer_.Response ()\n\
spaTrustTick_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustTick\"\n\n\n\
spaTrustClock_ : () -> Int\n\
spaTrustClock_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustClock\"\n\n\n";

/// One Msg argument the view builds from a part of its type's literals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiteralSet {
    pub ctor: String,
    pub pos: usize,
    pub binder: String,
    /// Each literal as a backend expression (`Home`, `3`, `True`).
    pub values: Vec<String>,
}

/// The Msg arguments the view builds from a part of their type's literals
/// only, in a Msg nothing else builds, each literal written as the backend
/// can name it (a number, `True` / `False`, a plain string, a constructor of a
/// type the entry module declares). Any other partial set is accepted as sent
/// (`[W1101]`).
pub(crate) fn literal_sets(
    report: &SpaPartitionReport,
    classes: &Classes,
    built: &BTreeMap<String, BTreeSet<base::DefId>>,
    entry_module: &str,
) -> Vec<LiteralSet> {
    let p = &report.provenance;
    let mut out = Vec::new();
    for a in classes
        .args
        .iter()
        .filter(|a| a.class == InputClass::Unchecked)
    {
        let only_view = built
            .get(&a.ctor)
            .is_some_and(|ds| !ds.is_empty() && ds.iter().all(|d| p.view_defs.contains(d)));
        if !only_view || a.names.len() != 1 {
            continue;
        }
        let Some(sites) = p.sites.get(&a.ctor).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut lits: BTreeSet<String> = BTreeSet::new();
        let mut ok = true;
        for site in sites {
            match site.get(a.pos) {
                Some(v)
                    if !v.lits.is_empty()
                        && v.roots.is_empty()
                        // A bare literal of the argument's own type: a
                        // record or a list of literals is no literal.
                        && !v.carry
                        && !v.computed
                        && v.opaque.is_none() =>
                {
                    lits.extend(v.lits.iter().cloned());
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let values: Option<Vec<String>> = lits
            .iter()
            .map(|l| backend_literal(l, entry_module))
            .collect();
        let Some(values) = values else {
            continue;
        };
        out.push(LiteralSet {
            ctor: a.ctor.clone(),
            pos: a.pos,
            binder: a.names[0].clone(),
            values,
        });
    }
    out
}

/// A provenance literal (`Int.3`, `Bool.True`, `String."x"`, `Main.Tab.Home`)
/// as an expression of the generated backend, when it can name it.
fn backend_literal(l: &str, entry_module: &str) -> Option<String> {
    if let Some(n) = l.strip_prefix("Int.") {
        return n.parse::<i64>().ok().map(|n| n.to_string());
    }
    if let Some(b) = l.strip_prefix("Bool.") {
        return matches!(b, "True" | "False").then(|| b.to_string());
    }
    if let Some(q) = l.strip_prefix("String.") {
        let inner = q.strip_prefix('"')?.strip_suffix('"')?;
        return inner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_.:/@".contains(c))
            .then(|| format!("\"{inner}\""));
    }
    let (ty_path, ctor) = l.rsplit_once('.')?;
    let (module, _ty) = ty_path.rsplit_once('.')?;
    (module == entry_module
        && ctor.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && ctor.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then(|| ctor.to_string())
}

/// One Msg argument checked by a membership witness (spa_witness.go).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Member {
    /// The Msg constructor and the argument position.
    pub ctor: String,
    pub pos: usize,
    /// The argument's binder in the arm's pattern.
    pub binder: String,
    /// The signed list and its source id.
    pub field: String,
    pub id: u16,
    /// The dotted field path inside an element ("" for the element).
    pub path: String,
}

/// The Msg arguments a membership witness checks: an argument the view builds
/// only as a projection of an element of an enforced signed list (`Delete
/// note.id` for each `note` of `model.notes`), at one path, in a Msg nothing
/// but the view and subscriptions build, with a plain name in the arm's
/// pattern. Any other carried argument is accepted as sent and named in the
/// trust report.
pub(crate) fn members(
    report: &SpaPartitionReport,
    classes: &Classes,
    plan: &SignedPlan,
    built: &BTreeMap<String, BTreeSet<base::DefId>>,
) -> Vec<Member> {
    let p = &report.provenance;
    let mut out = Vec::new();
    for a in classes
        .args
        .iter()
        .filter(|a| a.class == InputClass::Carried)
    {
        // Built only where the walk recorded its sites.
        let only_view = built
            .get(&a.ctor)
            .is_some_and(|ds| !ds.is_empty() && ds.iter().all(|d| p.view_defs.contains(d)));
        if !only_view || a.names.len() != 1 {
            continue;
        }
        let Some(sites) = p.sites.get(&a.ctor) else {
            continue;
        };
        let mut path: Option<(String, Vec<String>)> = None;
        let mut ok = !sites.is_empty();
        for site in sites {
            let Some(v) = site.get(a.pos) else {
                ok = false;
                break;
            };
            let exact = v.lits.is_empty()
                && !v.computed
                && v.opaque.is_none()
                && v.roots.len() == 1
                && v.path.as_ref().is_some_and(|(f, steps)| {
                    v.roots.contains(&crate::spa_trust::Root::Field(f.clone()))
                        && steps.first().map(String::as_str) == Some("*")
                        && !steps[1..].iter().any(|s| s == "*")
                });
            if !exact || (path.is_some() && path != v.path) {
                ok = false;
                break;
            }
            path = v.path.clone();
        }
        let Some((field, steps)) = path.filter(|_| ok) else {
            continue;
        };
        let Some(id) = plan.id(&field) else {
            continue;
        };
        out.push(Member {
            ctor: a.ctor.clone(),
            pos: a.pos,
            binder: a.names[0].clone(),
            field,
            id,
            path: steps[1..].join("."),
        });
    }
    out
}

impl SignedPlan {
    pub fn active(&self) -> bool {
        !self.fields.is_empty()
    }

    /// The source table the runtime's build id covers: "<id> field:<name>"
    /// per enforced field, `;`-separated.
    pub fn table(&self) -> String {
        let mut rows: Vec<(u16, &String)> = self.fields.iter().map(|(f, id)| (*id, f)).collect();
        rows.sort();
        rows.iter()
            .map(|(id, f)| format!("{id} field:{f}"))
            .collect::<Vec<_>>()
            .join(";")
    }

    pub fn id(&self, field: &str) -> Option<u16> {
        self.fields.get(field).copied()
    }

    /// The build warnings: one `[W1108]` per signed field the backend does not
    /// check yet, with why.
    pub fn warnings(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .unrendered
            .iter()
            .map(|c| {
                format!(
                    "[W1106] the server Msg `{c}` is built nowhere in the app (no view, \
                     subscription, hook or command makes it), so the page never sends it. \
                     The backend refuses `POST /_rpc/{c}` with 400 and does not run its arm"
                )
            })
            .collect();
        out.extend(self.not_enforced.iter().map(|(f, why)| {
            format!(
                "[W1108] the server reads the model field `{f}`, which only server code \
                 fills, but the backend cannot check it yet: {why}. It accepts the value the \
                 request carries"
            )
        }));
        out
    }

    /// The trust report section.
    pub fn render(&self) -> String {
        let mut o = String::from(
            "\nSigned values (enforced at run time; docs/skyspa/auto-split.md §30):\n",
        );

        if self.fields.is_empty() {
            o.push_str("  none\n");
        }
        let mut rows: Vec<(u16, &String)> = self.fields.iter().map(|(f, id)| (*id, f)).collect();
        rows.sort();
        for (id, f) in rows {
            o.push_str(&format!(
                "  {f}: source {id}, tagged by the server, a forged value is refused (400), a replaced one is stale (409)\n"
            ));
        }
        for (f, why) in &self.not_enforced {
            o.push_str(&format!("  {f}: not enforced yet ({why})\n"));
        }
        o.push_str(
            "\nMsg arguments checked by a membership witness (an element of a signed list):\n",
        );
        if self.members.is_empty() {
            o.push_str("  none\n");
        }
        for m in &self.members {
            let at = if m.path.is_empty() {
                "an element".to_string()
            } else {
                format!("`.{}` of an element", m.path)
            };
            o.push_str(&format!(
                "  {} argument {} ({}): {at} of `{}`, a value in no element is refused (400)\n",
                m.ctor, m.pos, m.binder, m.field
            ));
        }
        o.push_str("\nMsg arguments limited to the literals the view sends (another value is refused, 400):\n");
        if self.literal_sets.is_empty() {
            o.push_str("  none\n");
        }
        for l in &self.literal_sets {
            o.push_str(&format!(
                "  {} argument {} ({}): {}\n",
                l.ctor,
                l.pos,
                l.binder,
                l.values.join(", ")
            ));
        }
        o.push_str("\nServer Msgs the page never sends (refused with 400):\n");
        if self.unrendered.is_empty() {
            o.push_str("  none\n");
        }
        for c in &self.unrendered {
            o.push_str(&format!("  {c}\n"));
        }
        o.push_str(
            "\nServer Msgs only a tick sends (spacing limited per page; the tick time is the server's clock):\n",
        );
        if self.ticks.is_empty() {
            o.push_str("  none\n");
        }
        for t in &self.ticks {
            let clock = if t.clock_binders.is_empty() {
                String::new()
            } else {
                format!(", `{}` from the server clock", t.clock_binders.join("`, `"))
            };
            o.push_str(&format!(
                "  {}: at least {} ms apart{clock}\n",
                t.ctor, t.spacing_ms
            ));
        }
        o
    }

    /// `spaFollowTags_ : List Msg -> List String`: the tag entries of the
    /// values the client arms will store from these Msgs. `None` when no
    /// enforced field has a storer arm.
    pub fn follow_tags_fn(&self) -> Option<String> {
        if self.storer_arms.iter().all(|(_, w)| w.is_empty()) {
            return None;
        }
        let mut arms = String::new();
        for (pat, writes) in &self.storer_arms {
            let body = if writes.is_empty() {
                "[]".to_string()
            } else {
                format!(
                    "[ {} ]",
                    writes
                        .iter()
                        .map(|(id, name)| entry(*id, name))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            arms.push_str(&format!("        {pat} ->\n            {body}\n\n"));
        }
        if !self.storers_exhaustive {
            arms.push_str("        _ ->\n            []\n\n");
        }
        Some(format!(
            "-- Signed values (docs/skyspa/auto-split.md §30): the values the client's\n\
             -- own arms store from these Msgs, as tag entries. The patterns are the\n\
             -- arms of `update`, in order, so the first that matches is the client's.\n\
             spaFollowTags_ : List Msg -> List String\n\
             spaFollowTags_ msgs_ =\n\
             \x20   SpaList_.concatMap spaFollowTag_ msgs_\n\n\n\
             spaFollowTag_ : Msg -> List String\n\
             spaFollowTag_ spaMsg_ =\n\
             \x20   case spaMsg_ of\n\
             {arms}\n"
        ))
    }
}

thread_local! {
    /// The typed root functions of the backend being generated: signed field
    /// name -> function name (see [`TypedRoots`]).
    static TYPED_ROOTS: std::cell::RefCell<BTreeMap<String, String>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

/// The names the generated backend gives a value of the app's model (the
/// decoded request, the answer, the init model, the settled SSR model).
const MODEL_VARS: &[&str] = &[
    "m",
    "m2",
    "m3_",
    "mFinal",
    "resolved",
    "spaInitM_",
    "spaCarryM_",
];

/// While alive, [`root`] of `<model>.<field>` calls the field's typed root
/// function (`spaRootOf_<field>_ : <field type> -> String`) instead of
/// writing `Codec.auto` inline. `Codec.auto` over a field read from the whole
/// model costs the type checker the model's size at every call site, so a
/// large app's backend checked in time quadratic in its fields; over a value
/// of the field's own type it costs that type's size, once per field.
pub(crate) struct TypedRoots(());

impl TypedRoots {
    /// Install the typed roots for `fields` (`(name, type text)`; a field
    /// whose type cannot be written keeps the inline form) and return the
    /// guard with the declarations the backend must carry.
    pub(crate) fn install(fields: &[(String, String)]) -> (TypedRoots, String) {
        let mut decls = String::new();
        TYPED_ROOTS.with(|t| {
            let mut t = t.borrow_mut();
            t.clear();
            for (name, ty) in fields {
                let f = format!("spaRootOf_{name}_");
                decls.push_str(&format!(
                    "{f} : {ty} -> String\n\
                     {f} v_ =\n    \
                     spaTrustRoot_ (SpaCodec_.toJson (SpaCodec_.auto v_) (SpaError_.redactAllForClient v_))\n\n\n"
                ));
                t.insert(name.clone(), f);
            }
        });
        (TypedRoots(()), decls)
    }
}

impl Drop for TypedRoots {
    fn drop(&mut self) {
        TYPED_ROOTS.with(|t| t.borrow_mut().clear());
    }
}

/// The canonical root of a value, as the generated code computes it: the
/// `Codec.auto` text of the value the client receives (errors redacted).
pub(crate) fn root(expr: &str) -> String {
    if let Some((var, field)) = expr.split_once('.') {
        if MODEL_VARS.contains(&var) && !field.contains('.') {
            if let Some(f) = TYPED_ROOTS.with(|t| t.borrow().get(field).cloned()) {
                return format!("({f} {expr})");
            }
        }
    }
    format!(
        "spaTrustRoot_ (SpaCodec_.toJson (SpaCodec_.auto ({expr})) (SpaError_.redactAllForClient ({expr})))"
    )
}

/// One tag entry: "<id> <root>".
pub(crate) fn entry(id: u16, expr: &str) -> String {
    format!("\"{id} \" ++ {}", root(expr))
}

/// One check entry: "<id> <root> <init root>".
pub(crate) fn check_entry(id: u16, expr: &str, init_expr: &str) -> String {
    format!(
        "\"{id} \" ++ {} ++ \" \" ++ {}",
        root(expr),
        root(init_expr)
    )
}

/// One witness check entry: "<id> <root the witness proves> <init root>".
pub(crate) fn witness_entry(m: &Member, arg: &str, init_expr: &str) -> String {
    format!(
        "\"{id} \" ++ spaTrustWitnessRoot_ req.body {pos} \"{path}\" (SpaCodec_.toJson (SpaCodec_.auto ({arg})) ({arg})) ++ \" \" ++ {init}",
        id = m.id,
        pos = m.pos,
        path = m.path,
        init = root(init_expr),
    )
}

/// The witness the client sends for one member argument, in the RPC URL's
/// fragment: `<pos>~<witness>` (spa_witness.go). `model` is the model the
/// arm runs on.
pub(crate) fn witness_url_part(m: &Member, model: &str, arg: &str) -> String {
    let list = format!("{model}.{}", m.field);
    format!(
        "\"{pos}~\" ++ SpaLib_.trustWitness (SpaCodec_.toJson (SpaCodec_.auto ({list})) (SpaError_.redactAllForClient ({list}))) \"{path}\" (SpaCodec_.toJson (SpaCodec_.auto ({arg})) ({arg}))",
        pos = m.pos,
        path = m.path,
    )
}

/// The kernel aliases the generated backend calls.
pub(crate) const KERNELS: &str = "\
-- Signed values (docs/skyspa/auto-split.md §30, runtime-go/rt/spa_trust.go):\n\
-- the server tags each value it sends in a signed field, and checks the tag\n\
-- of each such value a request carries before the model overlay. A value it\n\
-- did not send is refused (400); one it has since replaced is stale (409).\n\
spaTrustBoot_ : String -> Bool -> Task Error ()\n\
spaTrustBoot_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustBoot\"\n\n\n\
spaTrustRoot_ : String -> String\n\
spaTrustRoot_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustRoot\"\n\n\n\
spaTrustCheck_ : SpaServer_.Request -> List String -> Result SpaServer_.Response String\n\
spaTrustCheck_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustCheck\"\n\n\n\
spaTrustClaim_ : String -> Result SpaServer_.Response String\n\
spaTrustClaim_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustClaim\"\n\n\n\
spaTrustIssue_ : String -> List String -> SpaServer_.Response -> SpaServer_.Response\n\
spaTrustIssue_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustIssue\"\n\n\n\
spaTrustSeed_ : SpaServer_.Request -> List String -> String\n\
spaTrustSeed_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustSeed\"\n\n\n\
spaTrustWitnessRoot_ : String -> Int -> String -> String -> String\n\
spaTrustWitnessRoot_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustWitnessRoot\"\n\n\n\
spaTrustCarry_ : SpaServer_.Request -> (String -> List String) -> SpaServer_.Response\n\
spaTrustCarry_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustCarry\"\n\n\n\
spaTrustCarryMerge_ : String -> String -> String\n\
spaTrustCarryMerge_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustCarryMerge\"\n\n\n";

/// The boot request that carries stored signed values to a new page.
pub(crate) const CARRY_RPC: &str = "__spaCarry";

impl SignedPlan {
    /// `spaCarryRoots_`: the signed fields of a carry request (the saved
    /// model's spelling: `Codec.auto` of the model, as the client saves it)
    /// to "<sourceId> <root>" per field, computed as every root of a signed
    /// value is ([`root`]); `[]` when the text does not decode. The fields
    /// are laid over `init`'s model and decoded as the client decodes its
    /// saved model, so each value has its field's type and the client's
    /// spelling (the backend grows with the fields, once). The model is
    /// read through the kernels `Spa_modelToJson` / `Spa_modelFromJson`
    /// (`Codec.auto` of the model, byte for byte), not through `Codec.auto`
    /// itself: a `withClientCrypto` model holds a device key in a field that
    /// is never signed, and the `Encodable` bound of `Codec.auto` refuses the
    /// whole model type, so the backend did not type-check. Call while the
    /// [`TypedRoots`] guard is alive.
    /// `blank` is `init`'s model with its device-held keys cleared (the
    /// client clears them in its saved model too).
    pub(crate) fn carry_roots_fn(&self, model_anno: &str, blank: &str) -> String {
        let mut rows: Vec<(u16, &String)> = self.fields.iter().map(|(f, id)| (*id, f)).collect();
        rows.sort();
        let entries: Vec<String> = rows
            .iter()
            .map(|(id, f)| entry(*id, &format!("spaCarryM_.{f}")))
            .collect();
        format!(
            "-- A full load offers the signed values the page stored; the server carries\n\
             -- each one it can check against the version record of the page that stored\n\
             -- it (docs/skyspa/auto-split.md §30, runtime-go/rt/spa_trust_carry.go).\n\
             spaCarryHandler_ : SpaServer_.Handler\n\
             spaCarryHandler_ req =\n\
             \x20   SpaTask_.succeed (spaTrustCarry_ req spaCarryRoots_)\n\n\n\
             spaCarryBlank_ : {model_anno}\n\
             spaCarryBlank_ =\n\
             \x20   case init () of\n\
             \x20       ( b_, _ ) ->\n\
             \x20           {blank}\n\n\n\
             spaCarryToJson_ : {model_anno} -> String\n\
             spaCarryToJson_ =\n\
             \x20   SpaFfi_.kernel \"Spa_modelToJson\"\n\n\n\
             spaCarryFromJson_ : {model_anno} -> String -> Result Error {model_anno}\n\
             spaCarryFromJson_ =\n\
             \x20   SpaFfi_.kernel \"Spa_modelFromJson\"\n\n\n\
             spaCarryRoots_ : String -> List String\n\
             spaCarryRoots_ json_ =\n\
             \x20   case spaCarryFromJson_ spaCarryBlank_ (spaTrustCarryMerge_ (spaCarryToJson_ spaCarryBlank_) json_) of\n\
             \x20       Ok spaCarryM_ ->\n\
             \x20           [ {} ]\n\n\
             \x20       Err _ ->\n\
             \x20           []\n\n\n",
            entries.join(", ")
        )
    }
}

/// v0.33.0 P2: the kernels of the reach checks (auto-split §30): a server
/// Msg nothing in the app builds, and a Msg argument outside the literals the
/// view sends. Emitted when the app has either, with or without signed
/// values.
pub(crate) const REACH_KERNELS: &str = "\
-- Sky.Spa reach checks (docs/skyspa/auto-split.md §30): the backend runs only\n\
-- a Msg the page can send, with a value the page can send.\n\
spaTrustUnsent_ : String -> SpaServer_.Response\n\
spaTrustUnsent_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustUnsent\"\n\n\n\
spaTrustLiteral_ : String -> Bool -> Bool\n\
spaTrustLiteral_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustLiteral\"\n\n\n";

impl SignedPlan {
    /// The app has a reach check (an unsent Msg or a literal set).
    pub(crate) fn has_reach_checks(&self) -> bool {
        !self.unrendered.is_empty() || !self.literal_sets.is_empty()
    }
}

fn tail(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

/// Facts the plan reads besides the report.
pub(crate) struct PlanFacts<'a> {
    pub session: &'a [String],
    /// `update` is in the entry module (the follow-up tag function is
    /// generated there).
    pub update_in_entry: bool,
    /// v0.33.0 P3: the constructor names the entry module can write
    /// unqualified (its own unions, and those an import exposes with `T(..)`
    /// or `(..)`), and whether the Msg type name is among its names. With
    /// `update` in another module, a storer arm is tagged when every
    /// constructor its pattern names is here: the follow-up tag function is
    /// generated in the entry module.
    pub entry_ctors: &'a BTreeSet<String>,
    /// Fields that never ride the wire (device-held keys, secrets).
    pub off_wire: &'a BTreeSet<String>,
}

/// v0.33.0 P2: the source ids each route checks, as the client's
/// per-route tag table: `<Ctor>=<id>.<id>;…`. A page sends a route only the
/// tags of the sources that route's handler checks (the signed fields the
/// request carries and the lists a membership witness names), so a request
/// stays small however many signed values the page holds. A route not in the
/// table gets every tag (the client's fallback). "" when nothing is signed.
pub(crate) fn tag_routes(
    plan: &SignedPlan,
    routes: &[(String, crate::spa_partition::BranchIo)],
    model_fields: &[String],
) -> String {
    if plan.fields.is_empty() {
        return String::new();
    }
    // A route the table does not name gets every tag (spa_trust_client.go,
    // headersFor). A route that checks every signed field (each whole-model
    // arm) is left out, so the table grows with the partial routes, not
    // with routes times fields.
    let every: BTreeSet<u16> = plan
        .fields
        .values()
        .copied()
        .chain(plan.members.iter().map(|m| m.id))
        .collect();
    let mut out: Vec<String> = Vec::new();
    for (name, io) in routes {
        let carried: Vec<String> = if io.request_whole_model() {
            model_fields.to_vec()
        } else {
            io.request_fields()
        };
        let mut ids: BTreeSet<u16> = model_fields
            .iter()
            .filter(|f| carried.contains(f))
            .filter_map(|f| plan.id(f))
            .collect();
        for mb in plan.members.iter().filter(|mb| &mb.ctor == name) {
            if io.msg_args.contains(&mb.binder) {
                ids.insert(mb.id);
            }
        }
        if ids == every {
            continue;
        }
        let ids: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        out.push(format!("{name}={}", ids.join(".")));
    }
    out.join(";")
}

/// Decide the enforced fields (see the module doc).
pub(crate) fn plan(
    report: &SpaPartitionReport,
    classes: &Classes,
    facts: &PlanFacts,
) -> SignedPlan {
    let mut out = SignedPlan::default();
    // How each Msg constructor reaches the client.
    let server_heads: BTreeSet<String> = report
        .branches
        .iter()
        .filter(|b| b.server)
        .map(|b| tail(b.msg.split_whitespace().next().unwrap_or(&b.msg)))
        .collect();
    // Tagged in an answer (follow-ups, init RPC Msgs, task results).
    let mut answered: BTreeSet<String> = BTreeSet::new();
    // Run by the server inside the answer (a settled chain): its writes are
    // in the write set.
    let mut on_server: BTreeSet<String> = BTreeSet::new();
    // Delivered some way the server cannot tag in this release.
    let mut untaggable: BTreeMap<String, String> = BTreeMap::new();
    for (_, rm) in &report.client_result {
        answered.insert(tail(rm));
    }
    let mut unknown_follow = false;
    for fu in &report.follow_up {
        match &fu.ctors {
            Some(cs) if !fu.native => {
                for c in cs {
                    answered.insert(tail(c));
                }
            }
            Some(cs) => {
                for c in cs {
                    untaggable.insert(
                        tail(c),
                        format!(
                            "a follow-up of `{}` that a client effect produces",
                            fu.branch
                        ),
                    );
                }
            }
            None => unknown_follow = true,
        }
    }
    let chaining: BTreeSet<String> = report.chaining_branches.iter().map(|c| tail(c)).collect();
    for (head, conts) in &report.settle.continuations {
        if !server_heads.contains(&tail(head)) {
            continue;
        }
        for c in conts.iter().flatten() {
            if chaining.contains(&tail(head)) {
                on_server.insert(tail(c));
            } else {
                answered.insert(tail(c));
            }
        }
    }
    for c in report.settle.init_continuations.iter().flatten() {
        answered.insert(tail(c));
    }
    for c in report.settle.request_continuations.iter().flatten() {
        untaggable.insert(tail(c), "a `withRequest` continuation".into());
    }
    // v0.33.0 P3: a Msg a topic push builds is tagged in the push frame
    // (Spa_streamTopicSigned builds the same Msg from the app's own
    // `subscriptions` and tags what the client's arms store from it).
    for (c, sites) in &report.provenance.sites {
        let pushed = sites.iter().flatten().any(|v| {
            v.roots.contains(&crate::spa_trust::Root::Event(
                crate::spa_trust::EventKind::Push,
            ))
        });
        if pushed {
            answered.insert(tail(c));
        }
    }

    // The enforced fields.
    let mut next_id: u16 = 1;
    let ids: BTreeMap<String, u16> = report
        .model_fields
        .iter()
        .map(|f| {
            let id = next_id;
            next_id = next_id.saturating_add(1);
            (f.name.clone(), id)
        })
        .collect();
    for fc in &classes.fields {
        if fc.class != InputClass::Signed || facts.session.contains(&fc.field) {
            continue;
        }
        if facts.off_wire.contains(&fc.field) {
            continue;
        }
        let why = blocking_writer(
            report,
            &fc.field,
            facts,
            &answered,
            &on_server,
            &untaggable,
            unknown_follow,
        );
        match why {
            Some(w) => out.not_enforced.push((fc.field.clone(), w)),
            None => {
                if let Some(id) = ids.get(&fc.field) {
                    out.fields.insert(fc.field.clone(), *id);
                }
            }
        }
    }
    if out.fields.is_empty() {
        return out;
    }

    // The storer arms of the enforced fields' constructors, in update order.
    let storer_ctors: BTreeSet<String> = report
        .provenance
        .arms
        .iter()
        .filter(|a| !a.server && answered.contains(&a.ctor))
        .filter(|a| a.direct.keys().any(|f| out.fields.contains_key(f)))
        .map(|a| a.ctor.clone())
        .collect();
    let all_heads: BTreeSet<String> = report
        .provenance
        .arms
        .iter()
        .map(|a| a.ctor.clone())
        .collect();
    for a in report
        .provenance
        .arms
        .iter()
        .filter(|a| storer_ctors.contains(&a.ctor))
    {
        let Some(pat) = report
            .branches
            .iter()
            .find_map(|b| b.arm.as_ref().filter(|s| s.index == a.index))
            .map(|s| s.pat_src.clone())
        else {
            continue;
        };
        let writes: Vec<(u16, String)> = if a.server {
            Vec::new()
        } else {
            a.direct
                .iter()
                .filter_map(|(f, name)| out.fields.get(f).map(|id| (*id, name.clone())))
                .collect()
        };
        out.storer_arms.push((pat, writes));
    }
    out.storers_exhaustive = !storer_ctors.is_empty() && storer_ctors == all_heads;
    out
}

/// Constructors every module sees without an import.
const PRELUDE_CTORS: &[&str] = &["Ok", "Err", "Just", "Nothing", "True", "False"];

/// The arm's pattern names only constructors the entry module sees
/// unqualified (and the entry sees the Msg type): the follow-up tag function
/// in the entry can use the pattern as written.
fn pattern_in_entry_scope(
    report: &SpaPartitionReport,
    index: usize,
    entry_ctors: &BTreeSet<String>,
) -> bool {
    if !entry_ctors.contains("Msg") {
        return false;
    }
    let Some(pat) = report
        .branches
        .iter()
        .find_map(|b| b.arm.as_ref().filter(|s| s.index == index))
        .map(|s| s.pat_src.clone())
    else {
        return false;
    };
    let mut word = String::new();
    let mut words = Vec::new();
    let mut in_str = false;
    for ch in pat.chars().chain(std::iter::once(' ')) {
        if ch == '"' {
            in_str = !in_str;
        }
        if !in_str && (ch.is_alphanumeric() || ch == '_' || ch == '.') {
            word.push(ch);
        } else {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
        }
    }
    words
        .iter()
        .filter(|w| w.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
        .all(|w| {
            !w.contains('.') && (PRELUDE_CTORS.contains(&w.as_str()) || entry_ctors.contains(w))
        })
}

/// The first writer of `field` the server cannot tag, as a reason.
fn blocking_writer(
    report: &SpaPartitionReport,
    field: &str,
    facts: &PlanFacts,
    answered: &BTreeSet<String>,
    on_server: &BTreeSet<String>,
    untaggable: &BTreeMap<String, String>,
    unknown_follow: bool,
) -> Option<String> {
    for a in report.provenance.arms.iter().filter(|a| !a.server) {
        if !a.fields.contains_key(field) {
            continue;
        }
        let c = &a.ctor;
        if let Some(why) = untaggable.get(c) {
            return Some(format!("the client arm `{c}` stores {why}"));
        }
        if on_server.contains(c) && !answered.contains(c) {
            continue;
        }
        if !answered.contains(c) {
            return Some(if unknown_follow {
                format!("the client arm `{c}` may store a follow-up the build could not read")
            } else {
                format!("the client arm `{c}` writes it from a Msg the server does not send")
            });
        }
        if !facts.update_in_entry && !pattern_in_entry_scope(report, a.index, facts.entry_ctors) {
            return Some(format!(
                "the client arm `{c}` stores it in an `update` outside the entry module, and \
                 its pattern names a constructor the entry module does not import"
            ));
        }
        if !a.direct.contains_key(field) {
            return Some(format!(
                "the client arm `{c}` stores it in a shape other than `( {{ model | {field} = x }}, cmd )`"
            ));
        }
    }
    None
}
