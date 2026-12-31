//! `[E2021]` (a WARNING): a credential held as a `String`.
//!
//! A password, an API key or a token belongs in the opaque
//! `Sky.Core.Secret.Secret` from the moment it enters the program: a `Secret`
//! redacts itself in logs and JSON, and the build refuses it in a `Codec`, a
//! `web:app` model, a Msg or a topic. A credential held as a `String` has none
//! of that, and nothing in the build says so. This lint names it.
//!
//! The rule, on the syntax of the project's own modules (never the stdlib,
//! never a fetched or path dependency, never a generated Sky.Spa leg):
//!
//! * A record field (in a type alias, a constructor payload or an annotation)
//!   or a top-level function parameter (its annotation's argument type paired
//!   with the parameter name in the definition) whose declared type is
//!   `String` or `Maybe String`.
//! * Whose name, split into words (camelCase and snake_case, case-insensitive),
//!   has a credential word as its head noun: `password`, `passwd`, `pwd`,
//!   `passphrase`, `passcode`, `secret`, `token`, `credential`, `bearer`,
//!   `apikey`, or the pairs `api key`, `private key`, `access key`, `signing
//!   key`, `encryption key`, `master key`. Only value-like words may follow
//!   it (`newPassword`, `passwordConfirm`, `secretHex`, `apiKeyValue`), so a
//!   field ABOUT a credential does not warn (`passwordHash`, `tokenUrl`,
//!   `apiKeyName`, `tokenExpiresAt`, `tokenCount`).
//! * `csrfToken` / `xsrfToken` (a value the page carries by design) and the
//!   pagination cursors (`pageToken`, `nextToken`, `continuationToken`) are
//!   not credentials.
//! * A top-level parameter named only `token` is a lexer or parser token, not
//!   a credential, when its function's body compares it (`==`, `/=`) with a
//!   string or char literal of at most 8 characters, or cases on it with such
//!   a literal pattern (`token == "#"`, `case token of "let" -> …`). A real
//!   credential is never that short, so `token == "dev-token-1234567"` still
//!   warns, and so does a more specific name (`accessToken`) (#469).
//! * A `Ui.form` submit record is exempt: its fields must be `String`
//!   (`[E2010]`), so the warning would have no fix there. A record is a form
//!   record when it is the payload of a constructor some module passes to
//!   `onSubmit` (`Ui.onSubmit SignIn` with `SignIn Credentials` or
//!   `SignIn { password : String }`). The handler wraps the field with
//!   `Secret.fromString` (docs/errors/E2021-credential-as-string.md). The
//!   constructor may reach `onSubmit` through a top-level helper's parameter
//!   (`form SignIn` with `form f = Ui.form [ Ui.onSubmit f ] …`), and the
//!   helper's annotation (`form : (Credentials -> Msg) -> …`) names the
//!   record too (#495).
//! * The build refuses a `Secret` in a Msg, in the model and in a type a
//!   `Codec` describes, so the warning never asks for one there (#497). A
//!   field of the `Msg` type (or of a type it holds) is what the page sends,
//!   like a form record, and is exempt: the server arm wraps it. A field of
//!   the model, or of a type a `Codec` / `Store` / `Table` / `Codec.object`
//!   describes (or a type either holds), warns with the pattern that works
//!   there: a codec row stores the digest or a sealed value, and a client
//!   app keeps the credential out of the model, in `Std.Session` state.
//!
//! * A top-level parameter whose every use is an argument of a constructor of
//!   the `Msg` type (or of a type it holds) does not warn: it only becomes a
//!   Msg payload, which the build refuses as a `Secret`, and the server arm
//!   that receives it wraps it (`view model token = … Ui.onSubmit (Submit
//!   token)`, a reset token from the page URL, #536). Any other use of it
//!   (`"Bearer " ++ token`) still warns.
//!
//! Each field or parameter warns once, at its own line.

use std::collections::BTreeSet;
use syntax::ast::{self, AstNode};
use syntax::{SyntaxKind, SyntaxNode};

/// The doc page the warning links.
const DOC: &str = "See docs/errors/E2021-credential-as-string.md";

/// A credential word on its own.
const SINGLE: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "passphrase",
    "passcode",
    "secret",
    "token",
    "credential",
    "bearer",
    "apikey",
    "privatekey",
    "accesskey",
    "secretkey",
    "clientsecret",
    "refreshtoken",
    "accesstoken",
];

/// A credential written as two words (`apiKey`, `private_key`).
const PAIRS: &[(&str, &str)] = &[
    ("api", "key"),
    ("private", "key"),
    ("access", "key"),
    ("signing", "key"),
    ("encryption", "key"),
    ("master", "key"),
];

/// Words that may follow the credential word and still name its value.
const VALUE_SUFFIX: &[&str] = &[
    "value",
    "input",
    "plain",
    "plaintext",
    "raw",
    "text",
    "confirm",
    "confirmation",
    "again",
    "repeat",
    "hex",
    "b64",
    "base64",
    "pem",
    "bytes",
    "str",
    "string",
];

/// A word before the credential word that makes it something else.
const NOT_A_CREDENTIAL_BEFORE: &[&str] = &[
    "csrf",
    "xsrf",
    "page",
    "next",
    "prev",
    "previous",
    "continuation",
    "cursor",
    "sync",
    "pagination",
];

/// Split a Sky name into lower-case words: `apiKey` → `api key`,
/// `refresh_token` → `refresh token`, `APIKey` → `api key`.
fn words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' || c == '\'' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        let boundary = c.is_uppercase()
            && prev.is_some_and(|p| {
                p.is_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
            });
        if boundary && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Whether `name` names a credential (see the module doc).
pub(crate) fn is_credential_name(name: &str) -> bool {
    let w = words(name);
    // The LAST credential word (or pair) in the name, as (start, end) indices.
    let mut hit: Option<(usize, usize)> = None;
    for i in 0..w.len() {
        if SINGLE.contains(&w[i].as_str()) {
            hit = Some((i, i));
        }
        if i + 1 < w.len() && PAIRS.contains(&(w[i].as_str(), w[i + 1].as_str())) {
            hit = Some((i, i + 1));
        }
    }
    let Some((start, end)) = hit else {
        return false;
    };
    if !w[end + 1..]
        .iter()
        .all(|x| VALUE_SUFFIX.contains(&x.as_str()))
    {
        return false;
    }
    if start > 0 && NOT_A_CREDENTIAL_BEFORE.contains(&w[start - 1].as_str()) {
        return false;
    }
    true
}

/// The longest literal that still reads as a lexical token (`"exposing"`).
const LEXICAL_LITERAL_MAX: usize = 8;

/// A string or char literal of at most [`LEXICAL_LITERAL_MAX`] characters,
/// parentheses ignored.
fn is_short_literal(node: &SyntaxNode) -> bool {
    let mut n = node.clone();
    while n.kind() == SyntaxKind::ParenExpr || n.kind() == SyntaxKind::PatParen {
        match n.children().next() {
            Some(c) => n = c,
            None => return false,
        }
    }
    if !matches!(
        n.kind(),
        SyntaxKind::Literal | SyntaxKind::PatString | SyntaxKind::PatChar
    ) {
        return false;
    }
    let toks: Vec<_> = n
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| !t.kind().is_trivia())
        .collect();
    let [t] = toks.as_slice() else { return false };
    if !matches!(t.kind(), SyntaxKind::String | SyntaxKind::Char) {
        return false;
    }
    let text = t.text();
    let inner = text
        .strip_prefix(['"', '\''])
        .and_then(|x| x.strip_suffix(['"', '\'']))
        .unwrap_or(text);
    inner.chars().count() <= LEXICAL_LITERAL_MAX
}

/// The expression is a bare reference to `name` (parentheses ignored).
fn is_ref_to(node: &SyntaxNode, name: &str) -> bool {
    let mut n = node.clone();
    while n.kind() == SyntaxKind::ParenExpr {
        match n.children().next() {
            Some(c) => n = c,
            None => return false,
        }
    }
    n.kind() == SyntaxKind::RefExpr && n.text().to_string().trim() == name
}

/// #469: the body reads the parameter `name` as a lexical token. It compares
/// it with a short literal, or cases on it with a short literal pattern.
fn read_as_lexical_token(body: &SyntaxNode, name: &str) -> bool {
    for n in body.descendants() {
        match n.kind() {
            SyntaxKind::BinExpr => {
                // Each `==` / `/=` with its operand on either side. A chain
                // may be flat, so pair each operator with its neighbours.
                let mut prev: Option<SyntaxNode> = None;
                let mut pending_eq = false;
                for e in n.children_with_tokens() {
                    if let Some(t) = e.as_token() {
                        if t.kind() == SyntaxKind::Op {
                            pending_eq = matches!(t.text(), "==" | "/=");
                        }
                    }
                    if let Some(c) = e.into_node() {
                        if pending_eq {
                            if let Some(p) = &prev {
                                if (is_ref_to(p, name) && is_short_literal(&c))
                                    || (is_short_literal(p) && is_ref_to(&c, name))
                                {
                                    return true;
                                }
                            }
                            pending_eq = false;
                        }
                        prev = Some(c);
                    }
                }
            }
            SyntaxKind::CaseExpr => {
                let Some(case) = ast::CaseExpr::cast(n.clone()) else {
                    continue;
                };
                let Some(subject) = case.subject() else {
                    continue;
                };
                if !is_ref_to(subject.syntax(), name) {
                    continue;
                }
                if case
                    .arms()
                    .filter_map(|a| a.pattern())
                    .any(|p| is_short_literal(p.syntax()))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// #536: `name` is used in `body`, and every use becomes the payload of one
/// of the Msg constructors `ctors`: an argument (not the head) of a call of
/// one (`Submit token`), a pipeline into one (`token |> Submit`,
/// `Submit <| token`), or a field of a record that is such an argument
/// (`Submit { token = token }`). Parentheses are ignored.
/// References are matched by name, so a shadowing binder of the same name
/// counts as a use (a rare shape; the lint errs towards silence there).
fn only_msg_payload(body: &SyntaxNode, name: &str, ctors: &BTreeSet<String>) -> bool {
    let is_ctor = |n: &SyntaxNode| {
        last_upper(&unparen(n).text().to_string()).is_some_and(|c| ctors.contains(&c))
    };
    let climb = |mut n: SyntaxNode| {
        while let Some(p) = n.parent().filter(|p| p.kind() == SyntaxKind::ParenExpr) {
            n = p;
        }
        n
    };
    let mut uses = 0usize;
    for r in body
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::RefExpr && n.text().to_string().trim() == name)
    {
        uses += 1;
        let mut arg = climb(r.clone());
        // `{ token = token }`: the record is the payload.
        if let Some(field) = arg.parent().filter(|p| p.kind() == SyntaxKind::RecordField) {
            match field
                .parent()
                .filter(|p| p.kind() == SyntaxKind::RecordExpr)
            {
                Some(rec) => arg = climb(rec),
                None => return false,
            }
        }
        let Some(parent) = arg.parent() else {
            return false;
        };
        if parent.kind() == SyntaxKind::BinExpr {
            let kids: Vec<SyntaxNode> = parent.children().collect();
            let op = parent
                .children_with_tokens()
                .filter_map(|e| e.into_token())
                .find(|t| t.kind() == SyntaxKind::Op)
                .map(|t| t.text().to_string());
            let ok = match (kids.as_slice(), op.as_deref()) {
                ([l, r], Some("|>")) => l == &arg && is_ctor(r),
                ([l, r], Some("<|")) => r == &arg && is_ctor(l),
                _ => false,
            };
            if !ok {
                return false;
            }
            continue;
        }
        let Some(call) = ast::CallExpr::cast(parent) else {
            return false;
        };
        let parts = call.parts();
        let Some((head, args)) = parts.split_first() else {
            return false;
        };
        if !args.iter().any(|a| a.syntax() == &arg) || !is_ctor(head.syntax()) {
            return false;
        }
    }
    uses > 0
}

/// The type as written, when it is `String` or `Maybe String` (parentheses
/// and layout ignored).
fn stringish(ty: &SyntaxNode) -> Option<&'static str> {
    let toks: Vec<String> = ty
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| {
            !t.kind().is_trivia() && !matches!(t.kind(), SyntaxKind::LParen | SyntaxKind::RParen)
        })
        .map(|t| t.text().to_string())
        .collect();
    let toks: Vec<&str> = toks.iter().map(String::as_str).collect();
    match toks.as_slice() {
        ["String"] => Some("String"),
        ["Maybe", "String"] => Some("Maybe String"),
        _ => None,
    }
}

fn first_type(node: &SyntaxNode) -> Option<SyntaxNode> {
    node.children().find(|c| ast::Type::can_cast(c.kind()))
}

fn first_lower(node: &SyntaxNode) -> Option<String> {
    node.children_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| t.kind() == SyntaxKind::LowerIdent)
        .map(|t| t.text().to_string())
}

/// The last segment of a (possibly qualified) capitalised name.
fn last_upper(text: &str) -> Option<String> {
    let t = text
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    let last = t.rsplit('.').next()?;
    (last.chars().next()?.is_uppercase() && last.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| last.to_string())
}

/// The expression without its parentheses.
fn unparen(node: &SyntaxNode) -> SyntaxNode {
    let mut n = node.clone();
    while n.kind() == SyntaxKind::ParenExpr {
        match n.children().next() {
            Some(c) => n = c,
            None => break,
        }
    }
    n
}

/// The last segment of a call head (`Ui.onSubmit` → `onSubmit`).
fn head_name(node: &SyntaxNode) -> String {
    let t = unparen(node).text().to_string();
    t.trim().rsplit('.').next().unwrap_or("").to_string()
}

/// A top-level function: its name, parameter names (by position) and body.
struct TopFn {
    name: String,
    params: Vec<Option<String>>,
    body: Option<SyntaxNode>,
    /// The annotation's argument types, by position.
    arg_types: Vec<SyntaxNode>,
}

/// The argument types of a function type (`a -> b -> c` → `[a, b]`).
fn fun_args(ty: &SyntaxNode) -> Vec<SyntaxNode> {
    let mut args: Vec<SyntaxNode> = Vec::new();
    let mut cur = ty.clone();
    while cur.kind() == SyntaxKind::TypeParen {
        match first_type(&cur) {
            Some(c) => cur = c,
            None => break,
        }
    }
    while cur.kind() == SyntaxKind::TypeFun {
        let kids: Vec<SyntaxNode> = cur
            .children()
            .filter(|c| ast::Type::can_cast(c.kind()))
            .collect();
        let [lhs, rhs] = kids.as_slice() else { break };
        args.push(lhs.clone());
        cur = rhs.clone();
    }
    args
}

fn top_fns(root: &SyntaxNode) -> Vec<TopFn> {
    let Some(sf) = ast::SourceFile::cast(root.clone()) else {
        return Vec::new();
    };
    let decls: Vec<ast::Decl> = sf.decls().collect();
    let mut out = Vec::new();
    for d in &decls {
        let ast::Decl::Value(v) = d else { continue };
        let Some(name) = v.name() else { continue };
        let params = v
            .params()
            .map(|ps| {
                ps.params()
                    .map(|p| match p {
                        ast::Pattern::Var(pv) => first_lower(pv.syntax()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let arg_types = decls
            .iter()
            .find_map(|d| match d {
                ast::Decl::TypeAnno(a) if a.name().is_some_and(|n| n.text() == name.text()) => {
                    a.ty().map(|t| fun_args(t.syntax()))
                }
                _ => None,
            })
            .unwrap_or_default();
        out.push(TopFn {
            name: name.text().to_string(),
            params,
            body: v.body().map(|b| b.syntax().clone()),
            arg_types,
        });
    }
    out
}

/// What reaches `onSubmit` in `roots`.
#[derive(Default)]
struct SubmitFlow {
    /// The constructors passed to `onSubmit` (`Ui.onSubmit SignIn`), also
    /// through a helper's parameter (`form SignIn` with `form f = … Ui.onSubmit
    /// f …`, #495).
    ctors: BTreeSet<String>,
    /// The record types a helper's annotation gives the constructor it passes
    /// to `onSubmit` (`form : (Creds -> Msg) -> …` → `Creds`), as the type
    /// node of each.
    arg_records: Vec<(usize, SyntaxNode)>,
}

/// The constructors (and record types) that reach `onSubmit` in `roots`,
/// directly or through a top-level helper's parameter, to a fixed point (a
/// helper may pass its parameter on to another helper).
fn submit_flow(roots: &[SyntaxNode]) -> SubmitFlow {
    let fns: Vec<Vec<TopFn>> = roots.iter().map(top_fns).collect();
    // (helper name, parameter index): the parameter reaches `onSubmit`.
    let mut sinks: BTreeSet<(String, usize)> = BTreeSet::new();
    let mut flow = SubmitFlow::default();
    loop {
        let mut changed = false;
        for f in fns.iter().flatten() {
            let Some(body) = &f.body else { continue };
            for call in body.descendants().filter_map(ast::CallExpr::cast) {
                let parts = call.parts();
                let Some((head, args)) = parts.split_first() else {
                    continue;
                };
                let head = head_name(head.syntax());
                let positions: Vec<usize> = if head == "onSubmit" {
                    vec![0]
                } else {
                    sinks
                        .iter()
                        .filter(|(n, _)| *n == head)
                        .map(|(_, i)| *i)
                        .collect()
                };
                for i in positions {
                    let Some(arg) = args.get(i) else { continue };
                    let arg = unparen(arg.syntax());
                    if let Some(c) = last_upper(&arg.text().to_string()) {
                        flow.ctors.insert(c);
                    } else if arg.kind() == SyntaxKind::RefExpr {
                        let r = arg.text().to_string();
                        let r = r.trim();
                        if let Some(j) = f.params.iter().position(|p| p.as_deref() == Some(r)) {
                            changed |= sinks.insert((f.name.clone(), j));
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    // A sink parameter's annotated type `A -> Msg` names the form record `A`.
    for (mi, module) in fns.iter().enumerate() {
        for f in module {
            for (n, j) in &sinks {
                if *n != f.name {
                    continue;
                }
                let Some(t) = f.arg_types.get(*j) else {
                    continue;
                };
                if let Some(a) = fun_args(t).into_iter().next() {
                    flow.arg_records.push((mi, a));
                }
            }
        }
    }
    flow
}

/// Where a record field sits when a `Secret` cannot sit there (#497).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Position {
    /// A type a `Codec`, a `Store` or a `Table` describes (a row, a session
    /// state record): a `Codec` refuses a `Secret`.
    CodecRow,
    /// The app's model, or a type it holds: a client app (`web:app`, the
    /// native targets) refuses a `Secret` there, since every field reaches
    /// the browser.
    Model,
    /// A Msg payload, or a type it holds: a `web:app` Msg crosses the wire.
    Msg,
    /// A type only an encode-only codec describes (#557): the program only
    /// writes it out (a JSON response body), never stores or decodes it.
    /// A `Secret` has no place there either, so the warning has no fix and
    /// does not fire.
    Sent,
}

/// The `Std.Codec` functions that only write a value out, with the index of
/// their codec argument.
const ENCODE_ONLY: &[(&str, usize)] = &[("toJson", 0), ("toValue", 0), ("toXml", 1)];

/// The top-level codecs the program only encodes (#557): a binding annotated
/// `name : Codec T` whose every reference, in any project module, is the
/// codec argument of `Codec.toJson` / `Codec.toValue` / `Codec.toXml`
/// (qualified with the module's own name or alias for `Std.Codec`). A codec
/// passed anywhere else (decoded, stored, composed into another codec, given
/// to a helper) is not one. Parentheses are ignored. By (module, name).
fn encode_only_codecs(roots: &[SyntaxNode]) -> BTreeSet<TypeKey> {
    let modules = Modules::new(roots);
    // Per module: the qualifiers `Std.Codec` is written with.
    let codec_quals: Vec<Vec<String>> = roots
        .iter()
        .map(|r| {
            ast::SourceFile::cast(r.clone())
                .iter()
                .flat_map(|f| f.imports())
                .filter_map(|imp| {
                    let full = imp.name()?.syntax().text().to_string().trim().to_string();
                    (full == "Std.Codec").then(|| {
                        let mut q = vec![full];
                        if let Some(a) = imp.alias() {
                            q.push(a.text().to_string());
                        }
                        q
                    })
                })
                .flatten()
                .collect()
        })
        .collect();
    let climb = |mut n: SyntaxNode| {
        while let Some(p) = n.parent().filter(|p| p.kind() == SyntaxKind::ParenExpr) {
            n = p;
        }
        n
    };
    let encoded_at = |ui: usize, r: &SyntaxNode| -> bool {
        let arg = climb(r.clone());
        let Some(call) = arg.parent().and_then(ast::CallExpr::cast) else {
            return false;
        };
        let parts = call.parts();
        let Some((head, args)) = parts.split_first() else {
            return false;
        };
        let head: String = unparen(head.syntax())
            .text()
            .to_string()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let Some((qual, f)) = head.rsplit_once('.') else {
            return false;
        };
        if !codec_quals[ui].iter().any(|q| q == qual) {
            return false;
        }
        ENCODE_ONLY
            .iter()
            .any(|(name, i)| *name == f && args.get(*i).is_some_and(|a| a.syntax() == &arg))
    };
    let mut out = BTreeSet::new();
    for (mi, root) in roots.iter().enumerate() {
        let Some(sf) = ast::SourceFile::cast(root.clone()) else {
            continue;
        };
        for d in sf.decls() {
            let ast::Decl::TypeAnno(a) = d else { continue };
            let (Some(n), Some(t)) = (a.name(), a.ty()) else {
                continue;
            };
            if t.syntax().kind() != SyntaxKind::TypeApp
                || type_app_parts(t.syntax()).map(|(h, _)| h).as_deref() != Some("Codec")
            {
                continue;
            }
            let name = n.text().to_string();
            let mut uses = 0usize;
            let mut only_encoded = true;
            for (ui, uroot) in roots.iter().enumerate() {
                // The spellings of `name` in module `ui`: bare in its own
                // module (or when exposed elsewhere), `Q.name` through an
                // import of module `mi`.
                let mut spell: Vec<String> = vec![name.clone()];
                for (target, quals) in &modules.imports[ui] {
                    if *target == mi {
                        spell.extend(quals.iter().map(|q| format!("{q}.{name}")));
                    }
                }
                for r in uroot.descendants().filter(|n| {
                    n.kind() == SyntaxKind::RefExpr
                        && spell.contains(&n.text().to_string().trim().to_string())
                }) {
                    uses += 1;
                    if !encoded_at(ui, &r) {
                        only_encoded = false;
                    }
                }
            }
            if uses > 0 && only_encoded {
                out.insert((mi, name));
            }
        }
    }
    out
}

/// The type of an annotation of an encode-only codec: `app` is the whole
/// type of `name : Codec T` for a `name` in `sent`.
fn is_sent_codec_type(mi: usize, app: &SyntaxNode, sent: &BTreeSet<TypeKey>) -> bool {
    app.parent()
        .and_then(ast::TypeAnnoDecl::cast)
        .and_then(|a| a.name())
        .is_some_and(|n| sent.contains(&(mi, n.text().to_string())))
}

/// The type heads whose argument is a type a codec describes.
const CODEC_HEADS: &[&str] = &["Codec", "ObjectCodec", "Store", "Table"];

/// The head name and the argument types of a type application.
fn type_app_parts(app: &SyntaxNode) -> Option<(String, Vec<SyntaxNode>)> {
    let kids: Vec<SyntaxNode> = app
        .children()
        .filter(|c| ast::Type::can_cast(c.kind()))
        .collect();
    let (head, args) = kids.split_first()?;
    let name = head.text().to_string();
    let name = name.trim().rsplit('.').next()?.to_string();
    Some((name, args.to_vec()))
}

/// The type references in a type, as written (`List (Maybe Mail.Row)` →
/// List, Maybe, Mail.Row).
fn type_refs(ty: &SyntaxNode) -> Vec<String> {
    ty.descendants()
        .filter(|n| matches!(n.kind(), SyntaxKind::TypeCon | SyntaxKind::TypeQual))
        .map(|n| {
            n.text()
                .to_string()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        })
        .collect()
}

/// A type declaration: the module it is in and its name.
type TypeKey = (usize, String);

/// The modules of the project, for resolving a type reference to the module
/// that declares it.
struct Modules {
    /// Per module: the type names it declares.
    declares: Vec<BTreeSet<String>>,
    /// Per module: its imports of project modules, as (module index, the
    /// qualifiers it may be written with: its full name and its alias).
    imports: Vec<Vec<(usize, Vec<String>)>>,
}

impl Modules {
    fn new(roots: &[SyntaxNode]) -> Self {
        let files: Vec<Option<ast::SourceFile>> = roots
            .iter()
            .map(|r| ast::SourceFile::cast(r.clone()))
            .collect();
        let names: Vec<Option<String>> = files
            .iter()
            .map(|f| {
                f.as_ref()?
                    .module_header()?
                    .name()
                    .map(|n| n.syntax().text().to_string().trim().to_string())
            })
            .collect();
        let declares = files
            .iter()
            .map(|f| {
                f.iter()
                    .flat_map(|f| f.decls())
                    .filter_map(|d| match d {
                        ast::Decl::Alias(a) => a.name().map(|n| n.text().to_string()),
                        ast::Decl::Union(u) => u.name().map(|n| n.text().to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        let imports = files
            .iter()
            .map(|f| {
                f.iter()
                    .flat_map(|f| f.imports())
                    .filter_map(|imp| {
                        let full = imp.name()?.syntax().text().to_string();
                        let full = full.trim().to_string();
                        let target = names.iter().position(|n| n.as_deref() == Some(&full))?;
                        let mut quals = vec![full];
                        if let Some(a) = imp.alias() {
                            quals.push(a.text().to_string());
                        }
                        Some((target, quals))
                    })
                    .collect()
            })
            .collect();
        Modules { declares, imports }
    }

    /// The declaration a reference written in module `mi` names: `Row` is
    /// the module's own `Row`, else an imported module's; `Mail.Row` is the
    /// `Row` of the module imported as `Mail`.
    fn resolve(&self, mi: usize, r: &str) -> Vec<TypeKey> {
        match r.rsplit_once('.') {
            Some((qual, name)) => self.imports[mi]
                .iter()
                .filter(|(t, quals)| {
                    quals.iter().any(|q| q == qual) && self.declares[*t].contains(name)
                })
                .map(|(t, _)| (*t, name.to_string()))
                .collect(),
            None if self.declares[mi].contains(r) => vec![(mi, r.to_string())],
            None => self.imports[mi]
                .iter()
                .filter(|(t, _)| self.declares[*t].contains(r))
                .map(|(t, _)| (*t, r.to_string()))
                .collect(),
        }
    }
}

/// The type declarations of `roots` whose values cannot hold a `Secret`, by
/// module and name, with the position each is in. Seeds: the `Msg` union and
/// the `Model` alias (also as named by `update`'s annotation), the argument
/// of a `Codec` / `Store` / `Table` type and of `Codec.object`. Each seed's
/// declaration passes its position on to the types it names, resolved in the
/// declaring module.
fn wire_types(
    roots: &[SyntaxNode],
    sent: &BTreeSet<TypeKey>,
) -> std::collections::BTreeMap<TypeKey, Position> {
    use std::collections::BTreeMap;
    let modules = Modules::new(roots);
    // declaration → the type nodes it holds.
    let mut decls: BTreeMap<TypeKey, Vec<SyntaxNode>> = BTreeMap::new();
    let mut seeds: Vec<(TypeKey, Position)> = Vec::new();
    let seed = |seeds: &mut Vec<(TypeKey, Position)>, mi: usize, r: &str, p: Position| {
        for k in modules.resolve(mi, r) {
            seeds.push((k, p));
        }
    };
    for (mi, root) in roots.iter().enumerate() {
        let Some(sf) = ast::SourceFile::cast(root.clone()) else {
            continue;
        };
        for d in sf.decls() {
            match d {
                ast::Decl::Alias(a) => {
                    let (Some(n), Some(t)) = (a.name(), a.ty()) else {
                        continue;
                    };
                    if n.text() == "Model" {
                        seeds.push(((mi, n.text().to_string()), Position::Model));
                    }
                    decls
                        .entry((mi, n.text().to_string()))
                        .or_default()
                        .push(t.syntax().clone());
                }
                ast::Decl::Union(u) => {
                    let Some(n) = u.name() else { continue };
                    if n.text() == "Msg" {
                        seeds.push(((mi, n.text().to_string()), Position::Msg));
                    }
                    let e = decls.entry((mi, n.text().to_string())).or_default();
                    for v in u.variants() {
                        e.extend(
                            v.syntax()
                                .children()
                                .filter(|c| ast::Type::can_cast(c.kind())),
                        );
                    }
                }
                ast::Decl::TypeAnno(a) => {
                    let (Some(n), Some(t)) = (a.name(), a.ty()) else {
                        continue;
                    };
                    if n.text() == "update" {
                        let args = fun_args(t.syntax());
                        for (i, pos) in [(0, Position::Msg), (1, Position::Model)] {
                            let Some(arg) = args.get(i) else { continue };
                            if let Some(head) = type_refs(arg).into_iter().next() {
                                seed(&mut seeds, mi, &head, pos);
                            }
                        }
                    }
                }
                ast::Decl::Value(_) => {}
            }
        }
        for app in root
            .descendants()
            .filter(|n| n.kind() == SyntaxKind::TypeApp)
        {
            if let Some((head, args)) = type_app_parts(&app) {
                if CODEC_HEADS.contains(&head.as_str()) {
                    let pos = if is_sent_codec_type(mi, &app, sent) {
                        Position::Sent
                    } else {
                        Position::CodecRow
                    };
                    for a in &args {
                        for r in type_refs(a) {
                            seed(&mut seeds, mi, &r, pos);
                        }
                    }
                }
            }
        }
        for call in root.descendants().filter_map(ast::CallExpr::cast) {
            let parts = call.parts();
            let [f, arg, ..] = parts.as_slice() else {
                continue;
            };
            if unparen(f.syntax()).text().to_string().trim() == "Codec.object" {
                let r: String = unparen(arg.syntax())
                    .text()
                    .to_string()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if last_upper(&r).is_some() {
                    seed(&mut seeds, mi, &r, Position::CodecRow);
                }
            }
        }
    }
    // A codec row first: its advice (store a digest) is the most specific.
    seeds.sort_by_key(|(_, p)| match p {
        Position::CodecRow => 0,
        Position::Model => 1,
        Position::Msg => 2,
        // Last: a type that is also stored, modelled or sent in a Msg takes
        // that position's advice.
        Position::Sent => 3,
    });
    let mut out: BTreeMap<TypeKey, Position> = BTreeMap::new();
    for (start, pos) in seeds {
        let mut stack = vec![start];
        while let Some(k) = stack.pop() {
            if out.contains_key(&k) || !decls.contains_key(&k) {
                continue;
            }
            out.insert(k.clone(), pos);
            for t in &decls[&k] {
                for r in type_refs(t) {
                    stack.extend(modules.resolve(k.0, &r));
                }
            }
        }
    }
    out
}

/// The position of a record field of module `mi`, when a `Secret` cannot
/// sit there: an enclosing `Codec` / `Store` / `Table` type, else the
/// top-level type declaration it is written in.
fn field_position(
    mi: usize,
    field: &SyntaxNode,
    wire: &std::collections::BTreeMap<TypeKey, Position>,
    sent: &BTreeSet<TypeKey>,
) -> Option<Position> {
    for a in field.ancestors() {
        match a.kind() {
            SyntaxKind::TypeApp
                if type_app_parts(&a).is_some_and(|(h, _)| CODEC_HEADS.contains(&h.as_str())) =>
            {
                if is_sent_codec_type(mi, &a, sent) {
                    return Some(Position::Sent);
                }
                return Some(Position::CodecRow);
            }
            SyntaxKind::AliasDecl => {
                let n = ast::AliasDecl::cast(a)?.name()?;
                return wire.get(&(mi, n.text().to_string())).copied();
            }
            SyntaxKind::UnionDecl => {
                let n = ast::UnionDecl::cast(a)?.name()?;
                return wire.get(&(mi, n.text().to_string())).copied();
            }
            _ => {}
        }
    }
    None
}

/// One finding: the declaration as written (`apiKey : String`), where, and
/// the position it sits in when a `Secret` cannot sit there.
pub(crate) struct Finding {
    pub decl: String,
    pub range: (u32, u32),
    position: Option<Position>,
}

impl Finding {
    pub(crate) fn message(&self) -> String {
        let decl = &self.decl;
        match self.position {
            None | Some(Position::Msg) | Some(Position::Sent) => format!(
                "[E2021] `{decl}` holds a credential as a String. Make it a `Secret` (import \
                 Sky.Core.Secret as Secret exposing (Secret)): it redacts itself in logs and JSON, \
                 and the build keeps it out of the browser. Wrap it where it enters with \
                 Secret.fromEnv / Secret.fromString, and call Secret.reveal only where a call needs \
                 the text. {DOC}"
            ),
            Some(Position::CodecRow) => format!(
                "[E2021] `{decl}` holds a credential as a String in a type a Codec describes, and \
                 the program decodes, stores or composes that codec. A Codec refuses a `Secret`, so \
                 do not store the credential itself: store its digest (a field such as \
                 `tokenDigest`, from Crypto.sha256 (Secret.reveal token), and look the row up by the \
                 digest), or seal it with Crypto.xchachaSeal (a field such as `tokenSealed`) when \
                 the program must read it back. A codec used only with Codec.toJson / toValue / \
                 toXml (a response body) does not warn. {DOC}"
            ),
            Some(Position::Model) => format!(
                "[E2021] `{decl}` holds a credential as a String in the app's model. On a \
                 server-rendered target (Sky.Live) make it a `Secret`. A client app (web:app and the \
                 native targets) refuses a `Secret` in the model, because every model field reaches \
                 the browser, so there keep the credential out of the model: send it to a server arm \
                 in a Msg, wrap it there with Secret.fromString, and keep what later requests need in \
                 Std.Session state (App.withSessionState) as its digest or sealed with \
                 Crypto.xchachaSeal. {DOC}"
            ),
        }
    }
}

/// The findings for each of `modules` (index-aligned with the input).
pub(crate) fn lint(modules: &[SyntaxNode]) -> Vec<Vec<Finding>> {
    let flow = submit_flow(modules);
    let ctors = &flow.ctors;
    let sent = encode_only_codecs(modules);
    let wire = wire_types(modules, &sent);
    // The form records: the record payload of a submit constructor, or the
    // alias it names, or the record a helper's annotation gives the
    // constructor it passes to `onSubmit`.
    let mut exempt_fields: BTreeSet<(usize, u32)> = BTreeSet::new();
    let mut form_aliases: BTreeSet<String> = BTreeSet::new();
    for (mi, t) in &flow.arg_records {
        let mut t = t.clone();
        while t.kind() == SyntaxKind::TypeParen {
            match first_type(&t) {
                Some(c) => t = c,
                None => break,
            }
        }
        if t.kind() == SyntaxKind::TypeRecord {
            for f in t
                .children()
                .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
            {
                exempt_fields.insert((*mi, f.text_range().start().into()));
            }
        } else if let Some(a) = last_upper(&t.text().to_string()) {
            form_aliases.insert(a);
        }
    }
    for (mi, root) in modules.iter().enumerate() {
        for v in root.descendants().filter_map(ast::UnionVariant::cast) {
            let Some(name) = v.name() else { continue };
            if !ctors.contains(name.text()) {
                continue;
            }
            for t in v
                .syntax()
                .children()
                .filter(|c| ast::Type::can_cast(c.kind()))
            {
                if t.kind() == SyntaxKind::TypeRecord {
                    for f in t
                        .children()
                        .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
                    {
                        exempt_fields.insert((mi, f.text_range().start().into()));
                    }
                } else if let Some(a) = last_upper(&t.text().to_string()) {
                    form_aliases.insert(a);
                }
            }
        }
    }
    for (mi, root) in modules.iter().enumerate() {
        for a in root.children().filter_map(ast::AliasDecl::cast) {
            let Some(name) = a.name() else { continue };
            if !form_aliases.contains(name.text()) {
                continue;
            }
            if let Some(ast::Type::Record(r)) = a.ty() {
                for f in r
                    .syntax()
                    .children()
                    .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
                {
                    exempt_fields.insert((mi, f.text_range().start().into()));
                }
            }
        }
    }

    // The constructors of the Msg type and of the types it holds (#536).
    let mut msg_ctors: BTreeSet<String> = BTreeSet::new();
    for (mi, root) in modules.iter().enumerate() {
        for u in root.children().filter_map(ast::UnionDecl::cast) {
            let Some(n) = u.name() else { continue };
            if wire.get(&(mi, n.text().to_string())) != Some(&Position::Msg) {
                continue;
            }
            for v in u.variants() {
                if let Some(c) = v.name() {
                    msg_ctors.insert(c.text().to_string());
                }
            }
        }
    }

    let mut out = Vec::with_capacity(modules.len());
    for (mi, root) in modules.iter().enumerate() {
        let mut found = Vec::new();
        // Record fields, wherever a record type is written.
        for f in root
            .descendants()
            .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
        {
            if exempt_fields.contains(&(mi, f.text_range().start().into())) {
                continue;
            }
            let (Some(name), Some(ty)) = (first_lower(&f), first_type(&f)) else {
                continue;
            };
            if let Some(shown) = stringish(&ty) {
                if is_credential_name(&name) {
                    let position = field_position(mi, &f, &wire, &sent);
                    // A Msg payload is what the page sends, like a form
                    // record: the build refuses a `Secret` there, so the
                    // server arm that receives it wraps it (#497). A type
                    // only an encode-only codec describes is what the program
                    // sends out, and a Codec refuses a `Secret` (#557).
                    if matches!(position, Some(Position::Msg | Position::Sent)) {
                        continue;
                    }
                    found.push(Finding {
                        decl: format!("{name} : {shown}"),
                        range: (f.text_range().start().into(), f.text_range().end().into()),
                        position,
                    });
                }
            }
        }
        // Top-level function parameters: the annotation's argument types,
        // paired with the parameter names of the definition.
        let file = root.clone();
        let Some(sf) = ast::SourceFile::cast(file) else {
            out.push(found);
            continue;
        };
        let decls: Vec<ast::Decl> = sf.decls().collect();
        for d in &decls {
            let ast::Decl::TypeAnno(anno) = d else {
                continue;
            };
            let (Some(name), Some(ty)) = (anno.name(), anno.ty()) else {
                continue;
            };
            let Some(def) = decls.iter().find_map(|d| match d {
                ast::Decl::Value(v) if v.name().is_some_and(|n| n.text() == name.text()) => {
                    Some(v.clone())
                }
                _ => None,
            }) else {
                continue;
            };
            let args = fun_args(ty.syntax());
            let Some(params) = def.params() else { continue };
            for (p, a) in params.params().zip(args.iter()) {
                let ast::Pattern::Var(v) = p else { continue };
                let Some(pname) = first_lower(v.syntax()) else {
                    continue;
                };
                if let Some(shown) = stringish(a) {
                    let lexical = words(&pname) == ["token"]
                        && def
                            .body()
                            .is_some_and(|b| read_as_lexical_token(b.syntax(), &pname));
                    let payload = def
                        .body()
                        .is_some_and(|b| only_msg_payload(b.syntax(), &pname, &msg_ctors));
                    if is_credential_name(&pname) && !lexical && !payload {
                        let r = v.syntax().text_range();
                        found.push(Finding {
                            decl: format!("{pname} : {shown}"),
                            range: (r.start().into(), r.end().into()),
                            position: None,
                        });
                    }
                }
            }
        }
        out.push(found);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::is_credential_name as c;

    #[test]
    fn credential_names() {
        for n in [
            "password",
            "newPassword",
            "passwordConfirm",
            "apiKey",
            "api_key",
            "apikey",
            "APIKey",
            "token",
            "accessToken",
            "refresh_token",
            "bearer",
            "clientSecret",
            "secretHex",
            "privateKey",
            "credential",
            "webhookSecret",
            "sessionToken",
        ] {
            assert!(c(n), "{n} should be a credential name");
        }
    }

    #[test]
    fn names_about_a_credential() {
        for n in [
            "tokenCount",
            "tokenUrl",
            "tokenId",
            "apiKeyName",
            "tokenExpiresAt",
            "passwordHash",
            "passwordHint",
            "csrfToken",
            "nextPageToken",
            "pageToken",
            "secretary",
            "tokenizer",
            "tokenTtlSeconds",
            "publicKey",
            "key",
            "email",
            "passwordError",
        ] {
            assert!(!c(n), "{n} should not be a credential name");
        }
    }
}
