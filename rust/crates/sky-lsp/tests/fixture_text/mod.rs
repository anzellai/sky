//! The fixture's `Main.sky` text and positions in it, for the LSP tests that
//! open the fixture as a document. A separate module from `common`, so a test
//! that only builds the fixture does not compile helpers it never calls.

pub fn main_text() -> String {
    std::fs::read_to_string(crate::common::fixtures().join("Main.sky")).unwrap()
}

/// The LSP `Position` (line, UTF-16 char) at byte offset `needle_start + plus`,
/// where `needle` is located inside `text`. Keeps hover targets robust to
/// reformatting of the fixture (no hand-counted columns).
pub fn pos_in(text: &str, needle: &str, plus: u32) -> tower_lsp::lsp_types::Position {
    let byte = text
        .find(needle)
        .unwrap_or_else(|| panic!("needle {needle:?} not in fixture"))
        + plus as usize;
    let mut line = 0u32;
    let mut col = 0u32;
    for (i, ch) in text.char_indices() {
        if i >= byte {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf16() as u32;
        }
    }
    tower_lsp::lsp_types::Position {
        line,
        character: col,
    }
}
