//! #455: a line comment right after `[`, `(` or `,` in a list, tuple or
//! record stays after that separator, and the declaration is formatted (it
//! used to be kept as written, with a warning).

use fmt::{format_report, format_source, is_formatted};

/// `src` is not formatted; the formatter must produce `expected`, keep no
/// part as written, and be idempotent.
fn check(src: &str, expected: &str) {
    let r = format_report(src);
    assert!(r.kept.is_empty(), "kept {:?}:\n{}", r.kept, r.text);
    assert_eq!(r.text, expected, "\n--- got ---\n{}", r.text);
    assert_eq!(format_source(&r.text), r.text, "not idempotent");
    assert!(is_formatted(&r.text));
}

#[test]
fn a_comment_after_the_open_bracket_and_a_comma_of_a_list() {
    let src = "module Main exposing (keys)\n\n\nkeys =\n    [ -- movement\n      \"h\", \"j\"\n    , -- editing\n      \"i\"\n    ]\n";
    let expected = "module Main exposing (keys)\n\n\nkeys =\n    [ -- movement\n      \"h\"\n    , \"j\"\n    , -- editing\n      \"i\"\n    ]\n";
    check(src, expected);
}

#[test]
fn a_comment_after_the_open_brace_and_a_comma_of_a_record() {
    let src = "module Main exposing (rec)\n\n\nrec =\n    { -- first\n      a = 1\n    , -- second\n      b   =   2\n    }\n";
    let expected = "module Main exposing (rec)\n\n\nrec =\n    { -- first\n      a = 1\n    , -- second\n      b = 2\n    }\n";
    check(src, expected);
}

#[test]
fn a_separator_comment_inside_a_nested_list() {
    let src = "module Main exposing (rows)\n\n\nrows =\n    [ [ -- one\n        1, 2 ]\n    , [ 3 ]\n    ]\n";
    let r = format_report(src);
    assert!(r.kept.is_empty(), "kept {:?}:\n{}", r.kept, r.text);
    assert!(r.text.contains("[ -- one\n"), "{}", r.text);
    assert_eq!(format_source(&r.text), r.text, "not idempotent");
}

#[test]
fn own_line_and_trailing_element_comments_are_unchanged() {
    // An own-line comment above an element still drains above it.
    let src = "module Main exposing (keys)\n\n\nkeys =\n    [ \"h\"\n\n    -- editing\n    , \"i\"\n    ]\n";
    let r = format_report(src);
    assert!(r.kept.is_empty(), "kept {:?}:\n{}", r.kept, r.text);
    assert!(r.text.contains("-- editing"), "{}", r.text);
    assert_eq!(format_source(&r.text), r.text);
}
