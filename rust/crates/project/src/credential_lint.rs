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
//!   `Secret.fromString` (docs/errors/E2021-credential-as-string.md).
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

/// The constructors passed to `onSubmit` in `roots` (`Ui.onSubmit SignIn`,
/// `onSubmit SignIn`, `Html.onSubmit SignIn`).
fn submit_ctors(roots: &[SyntaxNode]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for root in roots {
        for call in root.descendants().filter_map(ast::CallExpr::cast) {
            let parts = call.parts();
            let [f, arg, ..] = parts.as_slice() else {
                continue;
            };
            let head = f.syntax().text().to_string();
            if head.trim() == "onSubmit" || head.trim().ends_with(".onSubmit") {
                if let Some(c) = last_upper(&arg.syntax().text().to_string()) {
                    out.insert(c);
                }
            }
        }
    }
    out
}

/// One finding: the declaration as written (`apiKey : String`) and where.
pub(crate) struct Finding {
    pub decl: String,
    pub range: (u32, u32),
}

impl Finding {
    pub(crate) fn message(&self) -> String {
        format!(
            "[E2021] `{}` holds a credential as a String. Make it a `Secret` (import \
             Sky.Core.Secret as Secret exposing (Secret)): it redacts itself in logs and JSON, \
             and the build keeps it out of the browser. Wrap it where it enters with \
             Secret.fromEnv / Secret.fromString, and call Secret.reveal only where a call needs \
             the text. {DOC}",
            self.decl
        )
    }
}

/// The findings for each of `modules` (index-aligned with the input).
pub(crate) fn lint(modules: &[SyntaxNode]) -> Vec<Vec<Finding>> {
    let ctors = submit_ctors(modules);
    // The form records: the record payload of a submit constructor, or the
    // alias it names.
    let mut exempt_fields: BTreeSet<(usize, u32)> = BTreeSet::new();
    let mut form_aliases: BTreeSet<String> = BTreeSet::new();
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
                    found.push(Finding {
                        decl: format!("{name} : {shown}"),
                        range: (f.text_range().start().into(), f.text_range().end().into()),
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
            let mut args: Vec<SyntaxNode> = Vec::new();
            let mut cur = ty.syntax().clone();
            while cur.kind() == SyntaxKind::TypeFun {
                let kids: Vec<SyntaxNode> = cur
                    .children()
                    .filter(|c| ast::Type::can_cast(c.kind()))
                    .collect();
                let [lhs, rhs] = kids.as_slice() else { break };
                args.push(lhs.clone());
                cur = rhs.clone();
            }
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
                    if is_credential_name(&pname) && !lexical {
                        let r = v.syntax().text_range();
                        found.push(Finding {
                            decl: format!("{pname} : {shown}"),
                            range: (r.start().into(), r.end().into()),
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
