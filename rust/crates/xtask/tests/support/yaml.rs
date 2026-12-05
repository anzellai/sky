//! The YAML reader the workflow tests share. serde-saphyr (pure Rust) reads
//! the text into a `serde_json::Value`; it replaced serde_yaml 0.9 in v0.32.6
//! (deprecated, and built on unsafe-libyaml, RUSTSEC-2024-0449).
//!
//! The options read a workflow as YAML 1.2, as GitHub Actions and serde_yaml
//! do: only `true` / `false` are booleans (`on:` stays the key `"on"`),
//! `1_000` and `0755` stay text, a merge key `<<` is an ordinary key, and a
//! key written twice in one mapping is an error.

/// Parse YAML text into a JSON value, or say why it does not parse.
pub fn parse(text: &str) -> Result<serde_json::Value, String> {
    let options = serde_saphyr::options! {
        strict_booleans: true,
        underscored_numbers_as_strings: true,
        leading_zero_numbers_as_strings: true,
        merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
    };
    serde_saphyr::from_str_with_options(text, options).map_err(|e| e.to_string())
}
