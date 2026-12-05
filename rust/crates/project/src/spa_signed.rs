//! v0.33.0 P1: Sky.Spa signed values (docs/skyspa/auto-split.md §26).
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
//! Any other writer (a pushed value, a `withRequest` continuation, a client
//! effect, an arm of another shape, `update` outside the entry module) leaves
//! the field unenforced in this release, named in the trust report with the
//! reason, and accepted as before.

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

    /// The trust report section.
    pub fn render(&self) -> String {
        let mut o = String::from(
            "\nSigned values (enforced at run time; docs/skyspa/auto-split.md §26):\n",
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
            "-- Signed values (docs/skyspa/auto-split.md §26): the values the client's\n\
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

/// The canonical root of a value, as the generated code computes it: the
/// `Codec.auto` text of the value the client receives (errors redacted).
pub(crate) fn root(expr: &str) -> String {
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

/// The kernel aliases the generated backend calls.
pub(crate) const KERNELS: &str = "\
-- Signed values (docs/skyspa/auto-split.md §26, runtime-go/rt/spa_trust.go):\n\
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
spaTrustIssue_ : String -> List String -> SpaServer_.Response -> SpaServer_.Response\n\
spaTrustIssue_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustIssue\"\n\n\n\
spaTrustSeed_ : SpaServer_.Request -> List String -> String\n\
spaTrustSeed_ =\n\
\x20   SpaFfi_.kernel \"Spa_trustSeed\"\n\n\n";

fn tail(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

/// Facts the plan reads besides the report.
pub(crate) struct PlanFacts<'a> {
    pub session: &'a [String],
    /// `update` is in the entry module (the follow-up tag function is
    /// generated there).
    pub update_in_entry: bool,
    /// Fields that never ride the wire (device-held keys, secrets).
    pub off_wire: &'a BTreeSet<String>,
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
    for (c, sites) in &report.provenance.sites {
        let pushed = sites.iter().flatten().any(|v| {
            v.roots.contains(&crate::spa_trust::Root::Event(
                crate::spa_trust::EventKind::Push,
            ))
        });
        if pushed {
            untaggable.insert(tail(c), "a value pushed on a topic".into());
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
        if !facts.update_in_entry {
            return Some(format!(
                "the client arm `{c}` stores it in an `update` outside the entry module"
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
