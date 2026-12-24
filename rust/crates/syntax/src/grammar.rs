//! The grammar productions (doc 04 §7, doc 03). Recursive descent for
//! module/decl/type/pattern; a Pratt loop for the operator layer. Every layout
//! decision reads `col`/`newline_before`/`ws_before` vs the current
//! `block_indent` anchor — never a raw column peek scattered through the code
//! (the scar doc 04 §13 names).

use crate::kind::SyntaxKind::{self, *};
use crate::parser::{CompletedMarker, Parser, TokenSet};

// ---- token sets ----------------------------------------------------------

/// Atoms admissible as an *application argument* (doc 03 §5.1). Excludes
/// `lambda`/`if`/`let`/`case`, which need parens as arguments.
const ARG_START: TokenSet = TokenSet::new(&[
    Int,
    HexInt,
    Float,
    String,
    MultilineString,
    Char,
    LowerIdent,
    UpperIdent,
    TrueKw,
    FalseKw,
    LParen,
    LBrack,
    LBrace,
    Dot,
]);

const TYPE_ATOM_START: TokenSet = TokenSet::new(&[LowerIdent, UpperIdent, LParen, LBrace]);

const PAT_ATOM_START: TokenSet = TokenSet::new(&[
    Underscore,
    LowerIdent,
    UpperIdent,
    LParen,
    LBrack,
    LBrace,
    Int,
    HexInt,
    Float,
    String,
    MultilineString,
    Char,
    TrueKw,
    FalseKw,
]);

/// The tokens an expression line in a `let` block can start with: an
/// argument atom, or a `let`, `case`, `if`, a lambda or a negation. A line
/// that starts with another token is no expression, and keeps the
/// diagnostic it had before the bare-line rule.
const BARE_LINE_START: TokenSet = ARG_START.union(TokenSet::new(&[LetKw, CaseKw, IfKw, Backslash]));

const DECL_START: TokenSet = TokenSet::new(&[TypeKw, LowerIdent, UpperIdent]);

/// The tokens that begin a lexical top-level unit when they start a line at
/// column 1 (`parser::lexical_units`). They are the first tokens of the
/// top-level productions in [`source_file`]: `module` (the header),
/// `import`, and a declaration ([`DECL_START`]), less an upper-case name.
/// [`decl`] also reads an upper-case name, but at column 1 it is
/// also the first token of an expression (`Task.run …`, `Just x`), so it
/// continues the unit before it, as it did before units existed. A
/// lower-case name is the one token that can both begin a declaration and
/// continue an expression: at column 1 it always begins a declaration.
pub(crate) const UNIT_START: TokenSet = DECL_START
    .union(TokenSet::new(&[ModuleKw, ImportKw]))
    .without(UpperIdent);

/// The keywords that cannot begin a top-level unit ([`UNIT_START`]). At
/// column 1 such a keyword continues the unit before it, except when its
/// line reads as a declaration with the keyword as its name: the keyword,
/// then zero or more plain argument patterns (lower-case names, `_`) on the
/// same line, then `=` or `:` (`else = 2`, `of x = 2`, `in : Int`). Then it
/// also begins a unit (`parser::lexical_units`), so a broken declaration
/// before it cannot hide its error.
///
/// Such a line is never a valid continuation. The grammar reads what
/// follows each keyword as below, and none of it is a name (or `_`) list
/// that `=` or `:` ends:
///
/// - `then`, `else` ([`if_expr`]) and `in` ([`let_expr`]): an expression.
///   `=` and `:` never follow an expression: a binding's `=` follows its
///   name and parameters at the start of a binding ([`value_or_anno`],
///   [`let_binding`]), a record field's `=` or `:` follows `{`, `,` or `|`,
///   and `==` and `::` are other tokens.
/// - `of` ([`case_expr`]): a branch, which is a pattern and then `->`.
/// - `alias` ([`type_decl`]): an upper-case name.
/// - `exposing` ([`exposing_list`]): `(`.
/// - `as`: an upper-case name or `_` in an import ([`import_decl`]), and a
///   lower-case name in a pattern ([`pattern`]). That pattern can end a let
///   destructuring (`( a, b ) as p = e`, [`let_binding`]), so `as` with ONE
///   lower-case name and then `=` can continue a valid unit. The parser
///   decides that one shape by a trial parse (`parser::lexical_units`).
///   Every other shape (`as = e`, `as _ = e`, `as p q = e`, `as p : T`) is
///   never valid.
pub(crate) const NAME_ONLY_KEYWORDS: TokenSet =
    TokenSet::new(&[ThenKw, ElseKw, OfKw, InKw, AsKw, AliasKw, ExposingKw]);

// ---- entry ---------------------------------------------------------------

pub(crate) fn source_file(p: &mut Parser) {
    let m = p.start();
    // Each lexical top-level unit (the header, an import, a declaration)
    // starts a fresh diagnostic budget: only its first syntax error is
    // reported. The parser never reads past the end of a unit until
    // `begin_unit` starts the next one.
    p.begin_unit();
    if p.at(ModuleKw) {
        module_header(p);
        rest_of_unit(p);
    }
    p.begin_unit();
    while p.at(ImportKw) {
        import_decl(p);
        rest_of_unit(p);
        p.begin_unit();
    }
    // top-level anchor is column 1: a decl body continues while col > 1.
    // A unit's end reads as the end of input, so begin the next unit before
    // asking whether the input has ended.
    p.with_indent(1, |p| loop {
        p.begin_unit();
        if p.at_end() {
            break;
        }
        if p.at_any(DECL_START) {
            decl(p);
        } else if p.at_block_boundary() {
            // A non-declaration token sitting AT the top-level anchor (col 1
            // on a fresh line) — e.g. a stray `import` after a decl, or a
            // mis-indented keyword. `err_recover` early-returns at a block
            // boundary WITHOUT advancing, so calling it here would spin this
            // top-level loop forever (the token can never start a
            // declaration and is never consumed). Bump exactly one token to
            // guarantee forward progress — ill-formed input must terminate as
            // diagnostics, never hang (L7). Valid programs never reach here:
            // a well-formed top level is only decls after the imports.
            p.err_and_bump("expected a declaration");
        } else {
            // recover to the next declaration anchor rather than eating one
            // token at a time (doc 04 §11). Not at a block boundary here, so
            // `err_recover` consumes ≥1 token — progress is guaranteed.
            p.err_recover("expected a declaration", DECL_START);
        }
    });
    m.complete(p, SourceFile);
}

// ---- module header + imports --------------------------------------------

/// Tokens left in the header's or an import's unit after it parsed (`module
/// Main exposing (main) <- x`). They go into one ERROR node with one
/// diagnostic, so the imports after it still parse as imports: leaving them
/// to the declaration loop would read each later `import` as a broken
/// declaration, a cascade of follow-on errors.
fn rest_of_unit(p: &mut Parser) {
    if p.at_end() {
        return;
    }
    let m = p.start();
    p.error("expected a new line: the module header and each import end at the end of their line");
    while !p.at_end() {
        p.bump();
    }
    m.complete(p, Error);
}

fn module_name(p: &mut Parser) {
    let m = p.start();
    p.expect(UpperIdent);
    while p.at(Dot) && p.nth(1) == UpperIdent {
        p.bump(); // .
        p.bump(); // segment
    }
    m.complete(p, ModuleName);
}

fn module_header(p: &mut Parser) {
    let m = p.start();
    p.bump(); // module
    module_name(p);
    if p.at(ExposingKw) {
        exposing_list(p, ExposingList);
    }
    m.complete(p, ModuleHeader);
}

fn exposing_list(p: &mut Parser, kind: SyntaxKind) {
    let m = p.start();
    p.bump(); // exposing
              // `exposing` and `(` may be separated by a newline.
    p.expect(LParen);
    p.with_indent(0, |p| {
        if p.eat(DotDot) {
            // expose all
        } else {
            loop {
                if p.at(RParen) || p.at_end() {
                    break;
                }
                exposed_item(p);
                if !p.eat(Comma) {
                    break;
                }
            }
        }
        p.expect(RParen);
    });
    m.complete(p, kind);
}

fn exposed_item(p: &mut Parser) {
    match p.current() {
        LowerIdent => {
            let m = p.start();
            p.bump();
            m.complete(p, ExposedValue);
        }
        UpperIdent => {
            let m = p.start();
            p.bump();
            if p.at(LParen) {
                let cl = p.start();
                p.bump(); // (
                if p.eat(DotDot) {
                    // Type(..)
                } else {
                    loop {
                        if p.at(RParen) || p.at_end() {
                            break;
                        }
                        p.expect(UpperIdent);
                        if !p.eat(Comma) {
                            break;
                        }
                    }
                }
                p.expect(RParen);
                cl.complete(p, ExposedCtorList);
            }
            m.complete(p, ExposedType);
        }
        LParen => {
            // an operator, e.g. `(|>)`
            let m = p.start();
            p.bump(); // (
            if !p.at(RParen) {
                p.bump(); // the operator glyph
            }
            p.expect(RParen);
            m.complete(p, ExposedOperator);
        }
        _ => p.err_and_bump("expected an exposed value, type, or operator"),
    }
}

fn import_decl(p: &mut Parser) {
    let m = p.start();
    p.bump(); // import
    module_name(p);
    if p.at(AsKw) {
        let am = p.start();
        p.bump(); // as
        if p.at(UpperIdent) || p.at(Underscore) {
            p.bump();
        } else {
            p.error("expected an alias name after `as`");
        }
        am.complete(p, ImportAlias);
    }
    if p.at(ExposingKw) {
        exposing_list(p, ImportExposing);
    }
    m.complete(p, Import);
}

// ---- declarations --------------------------------------------------------

fn decl(p: &mut Parser) {
    match p.current() {
        TypeKw => type_decl(p),
        LowerIdent | UpperIdent => value_or_anno(p),
        _ => p.err_and_bump("expected a declaration"),
    }
}

fn value_or_anno(p: &mut Parser) {
    let m = p.start();
    p.bump(); // the binding / type name
    if p.at(Colon) {
        // `name : Type` annotation (the `:` may be on a continuation line).
        p.bump();
        p.with_indent(1, |p| {
            ty(p);
        });
        m.complete(p, TypeAnnoDecl);
    } else {
        // `name pat* = expr`. Each param is a constructor-application
        // pattern (`pattern_app`), so an unparenthesized uppercase
        // constructor greedily consumes its argument patterns —
        // `f onChange selected RadioOption value labelEl` binds three
        // params, the third being `RadioOption value labelEl`. This
        // mirrors the Haskell oracle's `functionParams`/`pattern_`
        // (patternCtorArgs is greedy). A lowercase/paren/literal param
        // delegates to `pattern_atom`, so those are unchanged.
        let pl = p.start();
        while p.at_any(PAT_ATOM_START) && !p.at(Eq) {
            pattern_app(p);
        }
        pl.complete(p, ParamList);
        expect_eq(p);
        let body_col = p.col();
        p.with_indent(body_col, |p| {
            expr(p);
        });
        m.complete(p, ValueDecl);
    }
}

fn type_decl(p: &mut Parser) {
    let m = p.start();
    p.bump(); // type
    if p.eat(AliasKw) {
        p.expect(UpperIdent);
        type_var_list(p);
        p.expect(Eq);
        p.with_indent(1, |p| {
            ty(p);
        });
        m.complete(p, AliasDecl);
    } else {
        p.expect(UpperIdent);
        type_var_list(p);
        p.expect(Eq);
        p.with_indent(1, |p| {
            union_variants(p);
        });
        m.complete(p, UnionDecl);
    }
}

fn type_var_list(p: &mut Parser) {
    let m = p.start();
    while p.at(LowerIdent) {
        p.bump();
    }
    m.complete(p, TypeVarList);
}

fn union_variants(p: &mut Parser) {
    let m = p.start();
    variant(p);
    while p.at(Pipe) && p.at_continuation() {
        p.bump(); // |
        variant(p);
    }
    m.complete(p, UnionVariantList);
}

fn variant(p: &mut Parser) {
    let m = p.start();
    p.expect(UpperIdent);
    // constructor args are *atomic* types (typeAtomForCtor).
    while p.at_any(TYPE_ATOM_START) && p.at_continuation() && !p.at(Pipe) {
        type_atom(p);
    }
    m.complete(p, UnionVariant);
}

// ---- types ---------------------------------------------------------------

pub(crate) fn ty(p: &mut Parser) -> CompletedMarker {
    if p.depth_enter() {
        let cm = p.error_node();
        p.depth_leave();
        return cm;
    }
    let lhs = type_app(p);
    // function arrow (right-assoc); `->` may sit on a continuation line.
    let cm = if p.at(Arrow) && p.at_continuation() {
        let m = lhs.precede(p);
        p.bump(); // ->
        ty(p);
        m.complete(p, TypeFun)
    } else {
        lhs
    };
    p.depth_leave();
    cm
}

fn type_app(p: &mut Parser) -> CompletedMarker {
    let first = type_atom(p);
    if p.at_any(TYPE_ATOM_START) && p.at_continuation() {
        let m = first.precede(p);
        while p.at_any(TYPE_ATOM_START) && p.at_continuation() {
            type_atom(p);
        }
        m.complete(p, TypeApp)
    } else {
        first
    }
}

fn type_atom(p: &mut Parser) -> CompletedMarker {
    match p.current() {
        LowerIdent => {
            let m = p.start();
            p.bump();
            m.complete(p, TypeVar)
        }
        UpperIdent => {
            let m = p.start();
            p.bump();
            let mut qualified = false;
            while p.at(Dot) && (p.nth(1) == UpperIdent || p.nth(1) == LowerIdent) {
                p.bump(); // .
                p.bump(); // segment / final name
                qualified = true;
            }
            m.complete(p, if qualified { TypeQual } else { TypeCon })
        }
        LParen => type_paren(p),
        LBrace => type_record(p),
        _ => {
            let m = p.start();
            p.error("expected a type");
            if !p.at_end() {
                p.bump();
            }
            m.complete(p, Error)
        }
    }
}

fn type_paren(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // (
    if p.at(RParen) {
        p.bump();
        return m.complete(p, TypeUnit);
    }
    let is_tuple = p.with_indent(0, |p| {
        ty(p);
        let mut tuple = false;
        while p.at(Comma) {
            tuple = true;
            p.bump();
            if p.at(RParen) {
                break;
            }
            ty(p);
        }
        p.expect(RParen);
        tuple
    });
    m.complete(p, if is_tuple { TypeTuple } else { TypeParen })
}

fn type_record(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // {
    p.with_indent(0, |p| {
        if p.at(RBrace) {
            p.bump();
            return;
        }
        // row-poly: `{ r | f : T }`
        if p.at(LowerIdent) && p.nth(1) == Pipe {
            let rm = p.start();
            p.bump(); // row var
            rm.complete(p, RowVar);
            p.bump(); // |
        }
        loop {
            if p.at(RBrace) || p.at_end() {
                break;
            }
            let fm = p.start();
            p.expect(LowerIdent);
            p.expect(Colon);
            ty(p);
            fm.complete(p, TypeRecordField);
            if !p.eat(Comma) {
                break;
            }
        }
        p.expect(RBrace);
    });
    m.complete(p, TypeRecord)
}

// ---- patterns ------------------------------------------------------------

pub(crate) fn pattern(p: &mut Parser) -> CompletedMarker {
    if p.depth_enter() {
        let cm = p.error_node();
        p.depth_leave();
        return cm;
    }
    let lhs = pattern_cons(p);
    let cm = if p.at(AsKw) {
        let m = lhs.precede(p);
        p.bump(); // as
        p.expect(LowerIdent);
        m.complete(p, PatAlias)
    } else {
        lhs
    };
    p.depth_leave();
    cm
}

fn pattern_cons(p: &mut Parser) -> CompletedMarker {
    let lhs = pattern_app(p);
    if p.at(Colon2) {
        let m = lhs.precede(p);
        p.bump(); // ::
        pattern_cons(p); // right-assoc
        m.complete(p, PatCons)
    } else {
        lhs
    }
}

fn pattern_app(p: &mut Parser) -> CompletedMarker {
    if p.at(UpperIdent) {
        let m = p.start();
        p.bump(); // ctor head
        let mut qualified = false;
        while p.at(Dot) && (p.nth(1) == UpperIdent || p.nth(1) == LowerIdent) {
            p.bump(); // .
            p.bump(); // segment / ctor
            qualified = true;
        }
        // atomic pattern arguments
        while p.at_any(PAT_ATOM_START) {
            pattern_atom(p);
        }
        m.complete(p, if qualified { PatCtorQual } else { PatCtor })
    } else {
        pattern_atom(p)
    }
}

fn pattern_atom(p: &mut Parser) -> CompletedMarker {
    // negative-literal pattern: `-` abutting a digit
    if p.at(Op) && p.cur_text() == "-" && !p.nth_ws_before(1) && is_num(p.nth(1)) {
        let m = p.start();
        p.bump(); // -
        p.bump(); // number
        return m.complete(p, PatNegate);
    }
    match p.current() {
        Underscore => {
            let m = p.start();
            p.bump();
            m.complete(p, PatWildcard)
        }
        LowerIdent => {
            let m = p.start();
            p.bump();
            m.complete(p, PatVar)
        }
        UpperIdent => {
            // nullary constructor (args are handled by pattern_app)
            let m = p.start();
            p.bump();
            let mut qualified = false;
            while p.at(Dot) && (p.nth(1) == UpperIdent || p.nth(1) == LowerIdent) {
                p.bump();
                p.bump();
                qualified = true;
            }
            m.complete(p, if qualified { PatCtorQual } else { PatCtor })
        }
        Int | HexInt => {
            let m = p.start();
            p.bump();
            m.complete(p, PatInt)
        }
        Float => {
            let m = p.start();
            p.bump();
            m.complete(p, PatFloat)
        }
        String | MultilineString => {
            let m = p.start();
            if p.at(String) && !is_terminated_string(p.cur_text()) {
                p.error("unterminated string literal — add a closing `\"`");
            }
            p.bump();
            m.complete(p, PatString)
        }
        Char => {
            let m = p.start();
            if !valid_char_literal(p.cur_text()) {
                p.error(char_error_msg());
            }
            p.bump();
            m.complete(p, PatChar)
        }
        TrueKw | FalseKw => {
            let m = p.start();
            p.bump();
            m.complete(p, PatBool)
        }
        LParen => pattern_paren(p),
        LBrack => pattern_list(p),
        LBrace => pattern_record(p),
        _ => {
            let m = p.start();
            p.error("expected a pattern");
            if !p.at_end() {
                p.bump();
            }
            m.complete(p, Error)
        }
    }
}

fn pattern_paren(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // (
    if p.at(RParen) {
        p.bump();
        return m.complete(p, PatUnit);
    }
    let is_tuple = p.with_indent(0, |p| {
        pattern(p);
        misplaced_bind(p);
        let mut tuple = false;
        while p.at(Comma) {
            tuple = true;
            p.bump();
            if p.at(RParen) {
                break;
            }
            pattern(p);
            misplaced_bind(p);
        }
        p.expect(RParen);
        tuple
    });
    m.complete(p, if is_tuple { PatTuple } else { PatParen })
}

fn pattern_list(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // [
    p.with_indent(0, |p| {
        if !p.at(RBrack) {
            pattern(p);
            misplaced_bind(p);
            while p.eat(Comma) {
                if p.at(RBrack) {
                    break;
                }
                pattern(p);
                misplaced_bind(p);
            }
        }
        p.expect(RBrack);
    });
    m.complete(p, PatList)
}

fn pattern_record(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // {
    p.with_indent(0, |p| {
        loop {
            if p.at(RBrace) || p.at_end() {
                break;
            }
            p.expect(LowerIdent);
            misplaced_bind(p);
            if !p.eat(Comma) {
                break;
            }
        }
        p.expect(RBrace);
    });
    m.complete(p, PatRecord)
}

// ---- expressions: Pratt layer --------------------------------------------

pub(crate) fn expr(p: &mut Parser) -> CompletedMarker {
    expr_bp(p, 0)
}

fn expr_bp(p: &mut Parser, min_bp: u8) -> CompletedMarker {
    if p.depth_enter() {
        let cm = p.error_node();
        p.depth_leave();
        return cm;
    }
    let mut lhs = app_expr(p);
    loop {
        if p.at(LArrow) && p.at_continuation() {
            // `a <- b` in an expression: a bind line written outside the
            // head of a `let` line (design §1). Diagnose it, and keep the
            // rest of the expression in the same ERROR node so one misuse
            // gives one diagnostic.
            let m = lhs.precede(p);
            p.error(BIND_OUTSIDE_LET);
            p.bump(); // <-
            expr_bp(p, 0);
            lhs = m.complete(p, Error);
            continue;
        }
        if !operator_continues(p) {
            break;
        }
        let (l_bp, r_bp) = bin_power(p);
        if l_bp < min_bp {
            break;
        }
        let m = lhs.precede(p);
        // consume the operator (Op glyph or `::`)
        p.bump();
        expr_bp(p, r_bp);
        lhs = m.complete(p, BinExpr);
    }
    p.depth_leave();
    lhs
}

/// The current token is a binary operator that continues the current
/// expression (same line, or a fresh line indented past the block anchor —
/// the `|>` pipeline shape).
fn operator_continues(p: &Parser) -> bool {
    if !(p.at(Op) || p.at(Colon2)) {
        return false;
    }
    !p.newline_before() || p.col() > p.block_indent
}

fn bin_power(p: &Parser) -> (u8, u8) {
    const fn left(prec: u8) -> (u8, u8) {
        (prec * 2, prec * 2 + 1)
    }
    const fn right(prec: u8) -> (u8, u8) {
        (prec * 2 + 1, prec * 2)
    }
    if p.at(Colon2) {
        return right(binary_op_precedence("::"));
    }
    let op = p.cur_text();
    let prec = binary_op_precedence(op);
    match op {
        // Right-associative operators.
        "<<" | "^" | "++" | "&&" | "||" | "<|" => right(prec),
        // Left-associative; comparisons are non-associative and climb left.
        _ => left(prec),
    }
}

/// The precedence of a binary operator (higher binds tighter). The parser
/// and the formatter share this table, so a formatter that groups an
/// operator chain by precedence groups it the way the parser built it.
pub fn binary_op_precedence(op: &str) -> u8 {
    match op {
        ">>" | "<<" => 9,
        "^" => 8,
        "*" | "/" | "//" | "%" => 7,
        "+" | "-" => 6,
        "++" | "::" => 5,
        "==" | "/=" | "<" | ">" | "<=" | ">=" => 4,
        "&&" => 3,
        "||" => 2,
        "|>" | "<|" => 0,
        _ => 9, // unknown operator (dead surface — no custom ops)
    }
}

fn app_expr(p: &mut Parser) -> CompletedMarker {
    let first = primary_expr(p);
    if !arg_continues(p) {
        return first;
    }
    let m = first.precede(p);
    while arg_continues(p) {
        if is_negative_literal_arg(p) {
            let nm = p.start();
            p.bump(); // -
            let lm = p.start();
            p.bump(); // number
            lm.complete(p, Literal);
            nm.complete(p, NegateExpr);
        } else {
            primary_expr(p);
        }
    }
    m.complete(p, CallExpr)
}

fn arg_continues(p: &Parser) -> bool {
    if p.at_end() {
        return false;
    }
    if is_negative_literal_arg(p) {
        return true;
    }
    if !p.at_any(ARG_START) {
        return false;
    }
    !p.newline_before() || p.col() > p.block_indent
}

fn is_negative_literal_arg(p: &Parser) -> bool {
    if !(p.at(Op) && p.cur_text() == "-" && p.ws_before()) {
        return false;
    }
    if p.nth_ws_before(1) || !is_num(p.nth(1)) {
        return false;
    }
    !p.newline_before() || p.col() > p.block_indent
}

fn is_num(k: SyntaxKind) -> bool {
    matches!(k, Int | HexInt | Float)
}

fn primary_expr(p: &mut Parser) -> CompletedMarker {
    let cm = atom(p);
    postfix(p, cm)
}

/// Field-access chains: `record.field.sub`.
fn postfix(p: &mut Parser, mut cm: CompletedMarker) -> CompletedMarker {
    while p.at(Dot) && !p.ws_before() && p.nth(1) == LowerIdent {
        let m = cm.precede(p);
        p.bump(); // .
        p.bump(); // field
        cm = m.complete(p, FieldAccess);
    }
    cm
}

/// A well-formed Sky character literal contains exactly one character: either a
/// single non-backslash codepoint (`'a'`, `'é'`) or a backslash followed by
/// exactly one codepoint (`'\n'`, `'\\'`, `'\''`). The lexer scans to the next
/// quote of any length, so `''` (empty), `'ab'` (multi), and `'\x41'`
/// (multi-codepoint escape) reach the parser as `Char` tokens — the oracle
/// rejects all three at parse, so we do too. Checking the RAW inner structure
/// (not a decoded value) is deliberate: decoding would accept `\x41`/`\u{}` the
/// oracle rejects and could reject `\d` the oracle accepts.
fn valid_char_literal(text: &str) -> bool {
    let Some(inner) = text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) else {
        return false; // unterminated / not a well-formed `'…'`
    };
    let n = inner.chars().count();
    (n == 1 && !inner.starts_with('\\')) || (n == 2 && inner.starts_with('\\'))
}

/// Whether a `String` token is terminated (has an unescaped closing `"`). The
/// lexer auto-closes an unterminated string at newline/EOF into the same `Str`
/// token, so the parser must reject it — else `msg = "oops` (no closing quote)
/// type-checks and go-builds clean (a check≢build hole; the oracle emits E0001).
fn is_terminated_string(text: &str) -> bool {
    let mut chars = text.chars();
    if chars.next() != Some('"') {
        return false;
    }
    let mut escaped = false;
    for c in chars {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return true;
        }
    }
    false
}

fn char_error_msg() -> &'static str {
    "a character literal must contain exactly one character — e.g. `'a'` or an \
     escape like `'\\n'` / `'\\\\'`"
}

fn atom(p: &mut Parser) -> CompletedMarker {
    match p.current() {
        Int | HexInt | Float => {
            let m = p.start();
            p.bump();
            m.complete(p, Literal)
        }
        String => {
            let m = p.start();
            if !is_terminated_string(p.cur_text()) {
                p.error("unterminated string literal — add a closing `\"`");
            }
            p.bump();
            m.complete(p, Literal)
        }
        Char => {
            let m = p.start();
            if !valid_char_literal(p.cur_text()) {
                p.error(char_error_msg());
            }
            p.bump();
            m.complete(p, Literal)
        }
        MultilineString => multiline_literal(p),
        TrueKw | FalseKw => {
            let m = p.start();
            p.bump();
            m.complete(p, Literal)
        }
        LowerIdent => {
            let m = p.start();
            p.bump();
            m.complete(p, RefExpr)
        }
        UpperIdent => {
            let m = p.start();
            p.bump();
            // A qualified path is `Upper(.Upper)*` optionally ended by ONE
            // `.lower` value segment. Module names are upper-case segments, so
            // the qualifier ends at the first lower-case segment: in
            // `Shape.origin.x` the value is `Shape.origin` and `.x` is a field
            // access, which `postfix` (via `primary_expr`) parses as it does for
            // `record.field`. Without the stop, the whole run became one
            // `QualRefExpr` and resolved as the undefined name `Shape.origin.x`.
            let mut qualified = false;
            while p.at(Dot) && !p.ws_before() && (p.nth(1) == LowerIdent || p.nth(1) == UpperIdent)
            {
                let value_segment = p.nth(1) == LowerIdent;
                p.bump(); // .
                p.bump(); // name
                qualified = true;
                if value_segment {
                    break;
                }
            }
            m.complete(p, if qualified { QualRefExpr } else { RefExpr })
        }
        Dot => {
            // accessor function `.field`
            let m = p.start();
            p.bump(); // .
            p.expect(LowerIdent);
            m.complete(p, AccessorExpr)
        }
        Op if p.cur_text() == "-" => {
            // unary negation at expression start: `-1`, `(-x)`, `-record.field`
            // (doc 03 §1.4/§5.1 — `Src.Negate`). Binary `-` is handled by Pratt
            // once there is an lhs.
            let m = p.start();
            p.bump(); // -
            primary_expr(p);
            m.complete(p, NegateExpr)
        }
        LParen => paren_expr(p),
        LBrack => list_expr(p),
        LBrace => record_expr(p),
        Backslash => lambda_expr(p),
        IfKw => if_expr(p),
        LetKw => let_expr(p),
        CaseKw => case_expr(p),
        _ => {
            let m = p.start();
            p.error("expected an expression");
            if !p.at_end() {
                p.bump();
            }
            m.complete(p, Error)
        }
    }
}

fn paren_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // (
    if p.at(RParen) {
        p.bump();
        return m.complete(p, UnitExpr);
    }
    // An operator section `(op)`: a binary operator alone in parentheses is
    // the operator as a two-argument function (`List.map2 (::) xs ys`).
    // `(-x)` is a negation and `(- x)` a parse of `-` applied, so only an
    // operator followed at once by `)` is a section.
    if (p.at(Op) || p.at(Colon2)) && p.nth(1) == RParen {
        p.bump(); // op
        p.bump(); // )
        return m.complete(p, OpSectionExpr);
    }
    let is_tuple = p.with_indent(0, |p| {
        expr(p);
        let mut tuple = false;
        while p.at(Comma) {
            tuple = true;
            p.bump();
            if p.at(RParen) {
                break;
            }
            expr(p);
        }
        p.expect(RParen);
        tuple
    });
    m.complete(p, if is_tuple { TupleExpr } else { ParenExpr })
}

fn list_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // [
    p.with_indent(0, |p| {
        if !p.at(RBrack) {
            expr(p);
            while p.eat(Comma) {
                if p.at(RBrack) {
                    break;
                }
                expr(p);
            }
        }
        p.expect(RBrack);
    });
    m.complete(p, ListExpr)
}

fn record_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // {
    let kind = p.with_indent(0, |p| {
        if p.at(RBrace) {
            p.bump();
            return RecordExpr;
        }
        // Update detection. The base is any value reference: a bare local
        // (`{ x | … }`) or a QUALIFIED path (`{ App.webDefaults | … }`). Record
        // FIELDS are always lowercase, so a leading UpperIdent is unambiguously
        // a qualified-base update (or an error) — never a literal. The base is
        // left as bare tokens in the CST (no wrapper node), exactly like the
        // bare case, so existing record-update CST/fmt/roundtrip goldens are
        // untouched.
        let update = (p.at(LowerIdent) && p.nth(1) == Pipe) || p.at(UpperIdent);
        if update {
            if p.at(UpperIdent) {
                // qualified base: `Upper(.Upper|.lower)*`, mirroring the atom
                // parser's QualRefExpr path.
                p.bump(); // Upper
                while p.at(Dot)
                    && !p.ws_before()
                    && (p.nth(1) == LowerIdent || p.nth(1) == UpperIdent)
                {
                    p.bump(); // .
                    p.bump(); // name
                }
            } else {
                p.bump(); // bare record name
            }
            p.expect(Pipe); // |
        }
        loop {
            if p.at(RBrace) || p.at_end() {
                break;
            }
            let fm = p.start();
            p.expect(LowerIdent);
            expect_eq(p);
            expr(p);
            fm.complete(p, RecordField);
            if !p.eat(Comma) {
                break;
            }
        }
        p.expect(RBrace);
        if update {
            RecordUpdate
        } else {
            RecordExpr
        }
    });
    m.complete(p, kind)
}

fn lambda_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // backslash
    let pl = p.start();
    while p.at_any(PAT_ATOM_START) && !p.at(Arrow) {
        // `pattern_app` so an uppercase constructor param consumes its
        // args (`\Just x -> …`), matching the oracle's `lambdaParams`.
        pattern_app(p);
    }
    pl.complete(p, ParamList);
    misplaced_bind(p);
    p.expect(Arrow);
    expr(p);
    m.complete(p, LambdaExpr)
}

fn if_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // if
    expr(p); // condition (stops at `then`)
    p.expect(ThenKw);
    expr(p); // then-branch (stops at `else`)
    p.expect(ElseKw);
    expr(p); // else-branch (a nested `if` folds an else-if chain)
    m.complete(p, IfExpr)
}

fn let_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // let
    let anchor = p.col(); // first binding's column
                          // A `let` needs at least one binding. An empty one was accepted, so a
                          // keyword used as the first binding's name (`let in = 1`) read as the end
                          // of the block, and the error landed far from the word.
    if p.at(InKw) || p.at_end() {
        p.error("expected a let binding");
    }
    let mut after_anno = false;
    loop {
        if p.at(InKw) || p.at_end() {
            break;
        }
        after_anno = let_binding(p, anchor, after_anno) == LetLine::Annotation;
        if p.at(InKw) {
            break;
        }
        // next sibling binding must align exactly at the anchor column.
        if p.newline_before() && p.col() == anchor {
            continue;
        }
        break;
    }
    p.expect(InKw);
    expr(p); // the `in` body
    m.complete(p, LetExpr)
}

/// The diagnostic for a `<-` outside a `let` line's head (design §1).
pub(crate) const BIND_OUTSIDE_LET: &str =
    "`<-` is a bind line; write it as a line of a `let` block";

/// The diagnostic for `x : T` directly before a bind line (design §2).
const ANNOTATION_ON_BIND_LINE: &str = "An annotation cannot go on a bind line. \
     Remove the annotation line before it, and annotate the expression after `<-` \
     instead: give the function it calls a type, e.g. `fetch : String -> Task Error User`.";

/// A `<-` in a case-arm pattern (`v <- x -> 1`).
const BIND_IN_CASE_ARM: &str = "a case arm uses `->`; a bind line `p <- e` goes in a `let` block";

/// A `let` line with a `<-` whose left side is not a bind-line pattern
/// (design §1). One rule for every such left side.
pub(crate) const BIND_LINE_FORM: &str = "a bind line is `pattern <- expression`. \
     The pattern is a name, `_`, `()`, or a pattern in parentheses, \
     e.g. `( a, b ) <- e`, `(x as y) <- e`. A function goes on an `=` line.";

/// A `let` line that starts with `<-`.
pub(crate) const BIND_LINE_NEEDS_PATTERN: &str =
    "a bind line needs a pattern: write `_ <- e` to run `e` and drop its result";

/// An unparenthesised tuple pattern on an `=` line (`a, b = e`).
const BARE_TUPLE_PATTERN: &str = "put the pattern in parentheses: `( a, b ) = e`";

/// What kind of line `let_binding` parsed.
#[derive(PartialEq, Eq)]
enum LetLine {
    Annotation,
    Equals,
    Bind,
}

/// `=` where a binding wants one. A `<-` there is the bind-line misuse
/// (`f a <- t`, `x <- t` at the top level): it is consumed with the
/// bind-line diagnostic so the expression after it still parses.
fn expect_eq(p: &mut Parser) {
    if p.at(LArrow) {
        p.err_and_bump(BIND_OUTSIDE_LET);
    } else {
        p.expect(Eq);
    }
}

/// A `<-` after a pattern or a parameter list where no bind line can be (a
/// case-arm pattern, a lambda or function parameter, a pattern inside
/// brackets): the bind-line misuse. The `<-` and the expression after it go
/// into one ERROR node with the bind-line diagnostic, so the misuse gives one
/// diagnostic and the rest of the construct still parses.
fn misplaced_bind(p: &mut Parser) {
    misplaced_bind_with(p, BIND_OUTSIDE_LET);
}

/// `misplaced_bind` with a hint for the position.
fn misplaced_bind_with(p: &mut Parser, hint: &str) {
    if p.at(LArrow) {
        let m = p.start();
        p.error(hint);
        p.bump(); // <-
        expr(p);
        m.complete(p, Error);
    }
}

/// `pat <- expr`: the pattern is already parsed under `m`.
fn bind_line_rest(p: &mut Parser, m: crate::parser::Marker, anchor: u32) {
    p.bump(); // <-
              // `x <- y <- e`: a second `<-` on the line. One `[E0001]`, and the
              // `y <-` goes into an ERROR node so `e` still parses as the line's
              // expression.
              // A nested `let` on the line owns its own `<-`.
    while let Some(off) = p
        .let_line_arrow(anchor)
        .filter(|&o| o > 0 && (0..o).all(|i| p.nth(i) != LetKw))
    {
        let start = p.pos();
        let last = p.let_line_last(anchor);
        let pat = p
            .short_text(start, start + off - 1)
            .unwrap_or("p")
            .to_string();
        let e = p
            .short_text(start + off + 1, last)
            .unwrap_or("e")
            .to_string();
        let err = p.start();
        p.error(format!(
            "one bind line binds one pattern: put `{pat} <- {e}` on its own line above"
        ));
        for _ in 0..=off {
            p.bump();
        }
        err.complete(p, Error);
    }
    p.with_indent(anchor, |p| {
        expr(p);
    });
    m.complete(p, BindBinding);
}

/// `x = <- e`: an `=` line whose expression starts with `<-` (the `=` is
/// just consumed; the line's pattern starts at token `start`). One
/// `[E0001]` naming the bind line, the `<-` in an ERROR node, and `e` still
/// parses as the line's expression.
fn eq_then_arrow(p: &mut Parser, anchor: u32, start: usize) {
    if !p.at(LArrow) {
        return;
    }
    let pat = p
        .short_text(start, p.pos().saturating_sub(2))
        .unwrap_or("p")
        .to_string();
    let last = p.let_line_last(anchor);
    let e = p.short_text(p.pos() + 1, last).unwrap_or("e").to_string();
    p.err_and_bump(format!(
        "write `{pat} <- {e}`: a bind line uses `<-` in place of `=`"
    ));
}

/// A `let` line with a `<-` at `off` tokens from the cursor, before any
/// `=` of its own. Its left side is a bind-line pattern when it parses as a
/// pattern that ends at the `<-`, and, when it starts with a lowercase name,
/// is that name alone (as on an `=` line, `x as y` and `x :: xs` need
/// parentheses, and `g x` is a function head). Any other left side is one
/// `[E0001]` with the bind-line form, and the expression after `<-` still
/// parses.
fn bind_line(p: &mut Parser, anchor: u32, after_anno: bool, off: usize) -> LetLine {
    let m = p.start();
    if off == 0 {
        p.error(BIND_LINE_NEEDS_PATTERN);
        bind_line_rest(p, m, anchor);
        return LetLine::Bind;
    }
    let lower_head = p.at(LowerIdent);
    let cp = p.checkpoint();
    pattern(p);
    let is_pattern = !p.errored_since(&cp)
        && p.at(LArrow)
        && p.consumed_since(&cp) == off
        && (!lower_head || off == 1);
    if is_pattern {
        if after_anno {
            p.error(ANNOTATION_ON_BIND_LINE);
        }
    } else {
        p.rewind(cp);
        let e = p.start();
        for _ in 0..off {
            p.bump();
        }
        p.error(BIND_LINE_FORM);
        e.complete(p, Error);
    }
    bind_line_rest(p, m, anchor);
    LetLine::Bind
}

/// The diagnostic for a `let` line with neither `=` nor `<-` (a bare
/// expression). `line` is the line's text when it is short, else its first
/// word and `…`.
pub(crate) fn bare_let_line(line: &str) -> std::string::String {
    format!(
        "a line in a `let` block needs `=` or `<-`. To run an effect and drop its result, \
         write `_ <- {line}`; to name a value, write `name = {line}`"
    )
}

/// A `let` line with neither `=` nor `<-` (`println "x"`): one `[E0001]` at
/// the line's start, and the line parses as an expression in an ERROR node.
fn bare_let_line_rest(p: &mut Parser, anchor: u32, last: usize) {
    let text = p.text_to(last);
    let shown = if text.contains('\n') || text.chars().count() > 40 {
        let head: std::string::String = text
            .split(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("")
            .to_string();
        format!("{head} …")
    } else {
        text.to_string()
    };
    let m = p.start();
    p.error_on_line(bare_let_line(&shown), last);
    let cp = p.checkpoint();
    p.with_indent(anchor, |p| {
        expr(p);
    });
    // A line no expression starts (`)`): take its tokens, so the block
    // moves on.
    if p.consumed_since(&cp) == 0 {
        while !p.at_end() && p.pos_le(last) {
            p.bump();
        }
    }
    m.complete(p, Error);
}

fn let_binding(p: &mut Parser, anchor: u32, after_anno: bool) -> LetLine {
    if let Some(off) = p.let_line_arrow(anchor) {
        return bind_line(p, anchor, after_anno, off);
    }
    if p.at_any(BARE_LINE_START) || (p.at(Op) && p.cur_text() == "-") {
        if let Some(last) = p.let_line_bare(anchor) {
            bare_let_line_rest(p, anchor, last);
            return LetLine::Equals;
        }
    }
    if p.at(LowerIdent) && p.nth(1) == Colon {
        // `name : Type` annotation binding
        let m = p.start();
        p.bump(); // name
        p.bump(); // :
        p.with_indent(anchor, |p| {
            ty(p);
        });
        m.complete(p, LetBinding);
        LetLine::Annotation
    } else if p.at(LowerIdent) && !matches!(p.nth(1), Colon2 | Comma) {
        // `name pat* = expr`
        let m = p.start();
        let start = p.pos();
        p.bump(); // name
        let pl = p.start();
        while p.at_any(PAT_ATOM_START) && !p.at(Eq) {
            // `pattern_app` so a constructor param consumes its args,
            // matching the oracle's greedy `pattern_` in let bindings.
            pattern_app(p);
        }
        pl.complete(p, ParamList);
        let eq = p.at(Eq);
        expect_eq(p);
        if eq {
            eq_then_arrow(p, anchor, start);
        }
        p.with_indent(anchor, |p| {
            expr(p);
        });
        m.complete(p, LetBinding);
        LetLine::Equals
    } else {
        // destructure: `(a, b) = e`, `{ x } = r`, `Just x = m`, `_ = e`.
        let m = p.start();
        let start = p.pos();
        pattern(p);
        if p.at(Comma) {
            // `a, b = e`: a tuple pattern without its parentheses. One
            // diagnostic, and the rest of the line goes into one ERROR node.
            let e = p.start();
            p.error(BARE_TUPLE_PATTERN);
            while p.eat(Comma) {
                pattern(p);
            }
            if p.eat(Eq) {
                p.with_indent(anchor, |p| {
                    expr(p);
                });
            }
            e.complete(p, Error);
            m.complete(p, DestructureBinding);
            return LetLine::Equals;
        }
        if p.eat(Eq) {
            eq_then_arrow(p, anchor, start);
        } else {
            p.expect(Eq);
        }
        p.with_indent(anchor, |p| {
            expr(p);
        });
        m.complete(p, DestructureBinding);
        LetLine::Equals
    }
}

fn case_expr(p: &mut Parser) -> CompletedMarker {
    let m = p.start();
    p.bump(); // case
    expr(p); // subject (stops at `of`)
    p.expect(OfKw);
    let anchor = p.col(); // first arm's column
                          // A `case` needs at least one branch: with none there is no pattern for
                          // the exhaustiveness check to test.
    if p.at_end() {
        p.error("expected a case branch");
    }
    loop {
        if p.at_end() {
            break;
        }
        // an arm must align exactly at the branch anchor.
        if p.newline_before() && p.col() != anchor {
            break;
        }
        match_arm(p, anchor);
        if !(p.newline_before() && p.col() == anchor) {
            break;
        }
    }
    m.complete(p, CaseExpr)
}

fn match_arm(p: &mut Parser, pat_col: u32) {
    let m = p.start();
    pattern(p);
    misplaced_bind_with(p, BIND_IN_CASE_ARM);
    p.expect(Arrow);
    // arm body binds `withIndent (max patCol bodyCol)` so the next sibling arm
    // is not slurped into this body (doc 03 §5.5).
    let body_col = p.col();
    let ind = pat_col.max(body_col);
    p.with_indent(ind, |p| {
        expr(p);
    });
    m.complete(p, MatchArm);
}

// ---- multiline string + interpolation (doc 04 §9) -----------------------

fn multiline_literal(p: &mut Parser) -> CompletedMarker {
    // Baseline: the `"""…"""` token is kept opaque inside a `MULTILINE_LITERAL`
    // node (byte-exact, zero error nodes). The interpolation interior split
    // (doc 04 §9) is layered on in `crate::interp` while preserving this
    // round-trip.
    let m = p.start();
    crate::interp::multiline(p);
    m.complete(p, MultilineLiteral)
}
