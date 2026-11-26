// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Identifier splitting for the history indexes
//! (`specs/Encrypted-Chat-History-Database.md`, "Identifier parts").
//!
//! A camelCase, PascalCase, snake_case or kebab-case term, a dotted name or
//! a path is indexed whole by the word index and, with the
//! `identifier-parts` feature, also as its parts, so `session_archive`,
//! `SessionArchive` and `sessionArchive` are all found by `session` and by
//! `archive`. The splitting is this one function, run before indexing and
//! before querying, so both backends (FTS5 and PostgreSQL) index and look up
//! the same parts; each backend's word index then stems them as it stems
//! words.
//!
//! The rules ([`identifier_parts`]):
//!
//! - the separators `_`, `-`, `.`, `/`, `\` and `:` split, as does any other
//!   character that is neither a letter nor a digit;
//! - inside a run of letters, a lowercase letter followed by an uppercase one
//!   splits (`sessionArchive`), and so does the last of several uppercase
//!   letters when a lowercase one follows it, so an acronym stays whole
//!   (`HTTPServer` is `http` and `server`);
//! - a letter next to a digit splits (`utf8`, `v2`, `base64`);
//! - letters without case (most scripts other than Latin, Greek, Cyrillic and
//!   Armenian) never split by case.
//!
//! Every part is lowercased. Only identifiers whose parts the word index does
//! not already hold separately are worth a second token stream: the word
//! tokenizers already split at separators, so [`parts_stream`] emits the
//! parts of an identifier only when a case or digit boundary splits one of
//! its alphanumeric runs.

/// Whether `c` separates identifier parts without being part of a word.
fn is_separator(c: char) -> bool {
    !c.is_alphanumeric()
}

/// Whether `c` may occur inside an identifier ([`parts_stream`]): a letter,
/// a digit or one of the separators an identifier is spelled with.
fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\' | ':')
}

/// The parts of `identifier`, lowercased, in order (see the module
/// documentation). Empty for a term without a letter or digit.
pub fn identifier_parts(identifier: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for run in identifier.split(is_separator).filter(|run| !run.is_empty()) {
        split_run(run, &mut parts);
    }
    parts
}

/// Split one run of letters and digits at its case and digit boundaries.
fn split_run(run: &str, parts: &mut Vec<String>) {
    let chars: Vec<char> = run.chars().collect();
    let mut start = 0;
    for i in 1..chars.len() {
        let previous = chars[i - 1];
        let current = chars[i];
        let next = chars.get(i + 1).copied();
        let digit_boundary = previous.is_numeric() != current.is_numeric();
        let lower_to_upper = previous.is_lowercase() && current.is_uppercase();
        // `HTTPServer`: split before the `S` of `Server`, the last capital of
        // a run of capitals that a lowercase letter follows.
        let acronym_end = previous.is_uppercase()
            && current.is_uppercase()
            && next.is_some_and(char::is_lowercase);
        if digit_boundary || lower_to_upper || acronym_end {
            parts.push(lowercase(&chars[start..i]));
            start = i;
        }
    }
    parts.push(lowercase(&chars[start..]));
}

fn lowercase(chars: &[char]) -> String {
    chars.iter().flat_map(|c| c.to_lowercase()).collect()
}

/// The runs of letters and digits of `text`, lowercased: what the word
/// tokenizers (`unicode61`, and PostgreSQL's parser over the folded text)
/// make of an identifier.
fn word_runs(text: &str) -> Vec<String> {
    text.split(is_separator)
        .filter(|run| !run.is_empty())
        .map(|run| run.chars().flat_map(char::to_lowercase).collect())
        .collect()
}

/// The identifier-parts token stream of `text`: for each identifier that a
/// case or digit boundary splits further than the word tokenizer does, its
/// parts separated by spaces; one identifier per line. Empty when no
/// identifier of `text` has such a boundary.
pub fn parts_stream(text: &str) -> String {
    let mut out = String::new();
    for identifier in text.split(|c: char| !is_identifier_char(c)) {
        if identifier.is_empty() || !identifier.chars().any(char::is_alphanumeric) {
            continue;
        }
        let parts = identifier_parts(identifier);
        if parts == word_runs(identifier) {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&parts.join(" "));
    }
    out
}

/// `text` lowercased with every identifier replaced by its parts and every
/// run of whitespace made one space: what a query's identifier phrase
/// ([`query_part_phrase`]) is looked for in when a search verifies a match.
pub fn parts_normalized(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split(|c: char| !is_identifier_char(c)) {
        for part in identifier_parts(word) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&part);
        }
    }
    out
}

/// The parts of a query term joined by single spaces, when the term has more
/// than one part; `None` for a term that is one word.
pub fn query_part_phrase(term: &str) -> Option<String> {
    let parts = identifier_parts(term);
    (parts.len() > 1).then(|| parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_styles_split_into_the_same_parts() {
        for spelling in [
            "sessionArchive",
            "SessionArchive",
            "session_archive",
            "session-archive",
            "SESSION_ARCHIVE",
            "session.archive",
            "session/archive",
            "session::archive",
            "__session_archive__",
        ] {
            assert_eq!(
                identifier_parts(spelling),
                ["session", "archive"],
                "{spelling}"
            );
        }
    }

    #[test]
    fn acronyms_stay_whole() {
        assert_eq!(identifier_parts("HTTPServer"), ["http", "server"]);
        assert_eq!(
            identifier_parts("parseHTTPRequest"),
            ["parse", "http", "request"]
        );
        assert_eq!(
            identifier_parts("XMLHttpRequest"),
            ["xml", "http", "request"]
        );
        assert_eq!(identifier_parts("IOError"), ["io", "error"]);
        assert_eq!(identifier_parts("URL"), ["url"]);
        assert_eq!(identifier_parts("getURL"), ["get", "url"]);
    }

    #[test]
    fn digits_split_from_letters() {
        assert_eq!(identifier_parts("utf8"), ["utf", "8"]);
        assert_eq!(identifier_parts("base64Encode"), ["base", "64", "encode"]);
        assert_eq!(identifier_parts("v2"), ["v", "2"]);
        assert_eq!(identifier_parts("2026"), ["2026"]);
        assert_eq!(identifier_parts("sha256sum"), ["sha", "256", "sum"]);
    }

    #[test]
    fn paths_and_dotted_names_split_at_every_segment() {
        assert_eq!(
            identifier_parts("/srv/data/heronLog.txt"),
            ["srv", "data", "heron", "log", "txt"]
        );
        assert_eq!(
            identifier_parts("crates\\ah-local-db\\src"),
            ["crates", "ah", "local", "db", "src"]
        );
        assert_eq!(
            identifier_parts("std::collections::BTreeMap"),
            ["std", "collections", "b", "tree", "map"]
        );
        assert_eq!(identifier_parts("a.b.c"), ["a", "b", "c"]);
    }

    #[test]
    fn unicode_letters_split_by_their_case_and_caseless_scripts_do_not() {
        assert_eq!(identifier_parts("ÉcoleNormale"), ["école", "normale"]);
        assert_eq!(identifier_parts("straßeName"), ["straße", "name"]);
        assert_eq!(identifier_parts("ΩmegaΔelta"), ["ωmega", "δelta"]);
        assert_eq!(identifier_parts("名前空間"), ["名前空間"]);
        assert_eq!(identifier_parts("变量_名"), ["变量", "名"]);
        assert!(identifier_parts("--").is_empty());
        assert!(identifier_parts("").is_empty());
    }

    #[test]
    fn the_stream_holds_only_identifiers_the_word_tokenizer_keeps_whole() {
        // `session_archive` is already two words to the word index; the
        // camel-case and digit spellings are not.
        assert_eq!(
            parts_stream("use session_archive, SessionArchive and utf8 here"),
            "session archive\nutf 8"
        );
        assert_eq!(parts_stream("see /srv/heronLog.txt"), "srv heron log txt");
        assert_eq!(parts_stream("plain words only"), "");
        assert_eq!(parts_stream(""), "");
    }

    #[test]
    fn normalized_text_and_query_phrases_meet() {
        let text = parts_normalized("Fixed  the SessionArchive bug in session_archive.rs");
        assert_eq!(text, "fixed the session archive bug in session archive rs");
        let phrase = query_part_phrase("sessionArchive").expect("two parts");
        assert_eq!(phrase, "session archive");
        assert!(text.contains(&phrase));
        assert_eq!(query_part_phrase("archive"), None);
        assert_eq!(query_part_phrase("HTTP"), None);
    }
}
