// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQL normalization and the checksum the runner records.
//!
//! SQLx hashes the raw bytes of a migration file, so a comment-only edit is
//! indistinguishable from a schema change: after commit 401c94800 reworded
//! comments in an issued migration, every installation refused to open ("was
//! previously applied but has been modified"). The policy since 2026-09-22 is
//! that the *meat* of a migration is immutable while its explanatory comments
//! may change, so the checksum recorded in the tracking table and validated on
//! every open is [`checksum`]: the SHA-384 of [`normalize_sql`], never of the
//! raw file.

use sha2::{Digest, Sha384};

/// Length in bytes of a migration checksum (SHA-384).
pub const CHECKSUM_LEN: usize = 48;

/// Whitespace outside literals: the ASCII set both SQLite and PostgreSQL skip
/// between tokens (SQLite additionally treats `\v` as space; PostgreSQL would
/// reject it, so including it can only make two invalid files compare equal).
/// Deliberately not Unicode whitespace, so the Python port in
/// `scripts/hooks/check-migrations-append-only.py` cannot drift from this.
const SQL_WHITESPACE: [u8; 6] = [b' ', b'\t', b'\n', b'\r', 0x0b, 0x0c];

/// A byte that can continue an unquoted identifier in PostgreSQL or SQLite:
/// ASCII alphanumerics, `_`, `$` (PostgreSQL) and every non-ASCII byte
/// (PostgreSQL allows letters with diacritics; SQLite allows any byte >= 0x80).
/// Used to decide whether an `E` or `$` starts a literal or ends an identifier.
fn continues_identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80
}

/// Reduce a migration file to the text the database engine actually executes:
/// comments removed and inter-token whitespace canonicalized, with every
/// literal and quoted identifier preserved byte for byte.
///
/// This is the definition of "the meat" of a migration. Two files with the
/// same normalized form apply the same schema, so a change that leaves it
/// unchanged is by definition a comment or formatting edit and is allowed on
/// a committed migration (`docs/Database-Migrations.md`). The rules are
/// intentionally simple, backend-agnostic and byte-oriented, so the Python
/// port in `scripts/hooks/check-migrations-append-only.py` can implement them
/// verbatim; the shared corpus `tests/fixtures/sql-normalization/` (repository
/// root) proves both implementations agree. Whenever the two lexers disagree
/// on a construct, the rule chosen is the one that classifies *more* text as
/// immutable, never less: a misclassification can then only refuse a harmless
/// edit, never admit a harmful one.
///
/// Outside literals:
///
/// * `-- ...` is a comment up to (not including) the end of the line;
/// * `/* ... */` is a comment up to the **first** `*/`. Block comments do not
///   nest: PostgreSQL nests them, SQLite does not, and the non-nesting rule is
///   the conservative one — text PostgreSQL would treat as the tail of a nested
///   comment is still treated as meat here, whereas the nesting rule would let
///   text SQLite executes be edited as if it were a comment. An unterminated
///   `/*` comments out the rest of the file (SQLite semantics; PostgreSQL would
///   reject the file, so nothing valid is affected);
/// * a comment counts as whitespace, and every run of whitespace (space, tab,
///   LF, CR, VT, FF) becomes exactly one space; leading and trailing
///   whitespace is removed. Nothing else is touched: keyword case, quoting
///   style and punctuation spacing all remain part of the meat.
///
/// Literals and quoted identifiers are copied verbatim, comment markers and
/// whitespace included:
///
/// * `'...'` with `''` as the escaped quote (both backends);
/// * `E'...'` / `e'...'` PostgreSQL escape strings, where a backslash escapes
///   the next byte (`\'` does not end the string) and `''` is still an escaped
///   quote. The prefix is only recognized when the `E` does not continue an
///   identifier (`CASE'x'` is the keyword `CASE` followed by a plain string);
/// * `$$...$$` and `$tag$...$tag$` PostgreSQL dollar quoting, where the tag is
///   `[A-Za-z_][A-Za-z0-9_]*` and the string ends at the first occurrence of the
///   same `$tag$`; a `$` that continues an identifier (`a$b$`) is not a tag.
///   Function bodies are dollar-quoted, so a comment *inside* a PL/pgSQL body
///   is part of the meat — the body is stored in the catalog and a changed
///   comment there really does change the database;
/// * `"..."` with `""` (both backends), `` `...` `` with ``` `` ``` and `[...]`
///   (SQLite's alternative identifier quotes; harmless for PostgreSQL, where
///   `[...]` only appears in array subscripts and is then merely kept
///   verbatim);
/// * an unterminated literal runs to the end of the file.
///
/// Known limitation, deliberately accepted: PostgreSQL joins two string
/// constants separated by a *newline* (`'a'\n'b'`) but not by a space; the
/// normalizer maps both to `'a' 'b'`, so such a reformat is judged
/// comment-only even though the second form fails to apply. Consumers that
/// apply their genesis file in a test cannot carry it for long.
pub fn normalize_sql(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    // Whitespace or a comment was seen since the last emitted byte; it is
    // flushed as one space when the next token starts, and dropped at the
    // edges of the file.
    let mut pending_space = false;
    let mut i = 0;

    // Copy `bytes[start..end]` as the start of a token.
    let emit = |out: &mut Vec<u8>, pending_space: &mut bool, start: usize, end: usize| {
        if *pending_space && !out.is_empty() {
            out.push(b' ');
        }
        *pending_space = false;
        out.extend_from_slice(&bytes[start..end]);
    };

    // Index just past the closing quote of a `q`-delimited literal starting at
    // `start`, where `qq` is an escaped quote; `n` if unterminated.
    let end_of_doubled_quote = |start: usize, q: u8| -> usize {
        let mut j = start + 1;
        while j < n {
            if bytes[j] == q {
                if j + 1 < n && bytes[j + 1] == q {
                    j += 2;
                    continue;
                }
                return j + 1;
            }
            j += 1;
        }
        n
    };

    // Index just past the closing quote of an `E'...'` string whose opening
    // quote is at `quote`.
    let end_of_escape_string = |quote: usize| -> usize {
        let mut j = quote + 1;
        while j < n {
            match bytes[j] {
                b'\\' => j += 2,
                b'\'' => {
                    if j + 1 < n && bytes[j + 1] == b'\'' {
                        j += 2;
                        continue;
                    }
                    return j + 1;
                }
                _ => j += 1,
            }
        }
        n
    };

    // If a dollar-quote tag starts at `start`, the index just past it.
    let dollar_tag_end = |start: usize| -> Option<usize> {
        let mut j = start + 1;
        if j < n && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
            j += 1;
            while j < n && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
        }
        (j < n && bytes[j] == b'$').then_some(j + 1)
    };

    let find = |needle: &[u8], from: usize| -> Option<usize> {
        (from..n.saturating_sub(needle.len() - 1)).find(|&k| bytes[k..].starts_with(needle))
    };

    while i < n {
        let byte = bytes[i];
        let next = bytes.get(i + 1).copied();
        let after_identifier = i > 0 && continues_identifier(bytes[i - 1]);
        let dollar_tag_end =
            (byte == b'$' && !after_identifier).then(|| dollar_tag_end(i)).flatten();
        if SQL_WHITESPACE.contains(&byte) {
            pending_space = true;
            i += 1;
        } else if byte == b'-' && next == Some(b'-') {
            pending_space = true;
            i = find(b"\n", i + 2).unwrap_or(n);
        } else if byte == b'/' && next == Some(b'*') {
            pending_space = true;
            i = find(b"*/", i + 2).map_or(n, |k| k + 2);
        } else if byte == b'\'' || byte == b'"' || byte == b'`' {
            let end = end_of_doubled_quote(i, byte);
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else if byte == b'[' {
            let end = find(b"]", i + 1).map_or(n, |k| k + 1);
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else if (byte == b'E' || byte == b'e') && next == Some(b'\'') && !after_identifier {
            let end = end_of_escape_string(i + 1);
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else if let Some(tag_end) = dollar_tag_end {
            let tag = &bytes[i..tag_end];
            let end = find(tag, tag_end).map_or(n, |k| k + tag.len());
            emit(&mut out, &mut pending_space, i, end);
            i = end;
        } else {
            emit(&mut out, &mut pending_space, i, i + 1);
            i += 1;
        }
    }
    // Only ASCII bytes are ever dropped or inserted, so multi-byte sequences
    // are copied whole and the result is valid UTF-8.
    String::from_utf8(out).expect("normalization preserves UTF-8")
}

/// The checksum the runner records for a migration and validates on every
/// open: SHA-384 of [`normalize_sql`], so only the meat counts.
pub fn checksum(sql: &str) -> [u8; CHECKSUM_LEN] {
    Sha384::digest(normalize_sql(sql).as_bytes()).into()
}

/// [`checksum`] as lowercase hex, the form used in pin manifests such as
/// `crates/ah-local-db/tests/fixtures/migration_checksums.sha384`.
pub fn checksum_hex(sql: &str) -> String {
    hex::encode(checksum(sql))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "runner")]
    use sqlx::migrate::{Migration, MigrationType};
    #[cfg(feature = "runner")]
    use std::borrow::Cow;

    #[test]
    fn normalization_strips_comments_and_collapses_whitespace() {
        assert_eq!(normalize_sql(""), "");
        assert_eq!(normalize_sql("   \n\t "), "");
        assert_eq!(normalize_sql("-- only a comment"), "");
        assert_eq!(normalize_sql("/* only */"), "");
        assert_eq!(
            normalize_sql("  SELECT\t1 ;\r\n\r\n-- c\nSELECT   2;\n"),
            "SELECT 1 ; SELECT 2;"
        );
        assert_eq!(normalize_sql("a/*x*/b"), "a b");
        assert_eq!(normalize_sql("a--x\nb"), "a b");
        assert_eq!(normalize_sql("a /* multi\nline */ b"), "a b");
        // Unterminated block comment: the rest of the file is a comment.
        assert_eq!(normalize_sql("a /* never closed\nb"), "a");
        // Block comments do not nest (SQLite semantics, the conservative choice).
        assert_eq!(normalize_sql("a /* x /* y */ z */ b"), "a z */ b");
        // Keyword case and punctuation spacing are meat.
        assert_ne!(
            normalize_sql("CREATE TABLE a (id TEXT)"),
            normalize_sql("create table a (id TEXT)")
        );
        assert_ne!(
            normalize_sql("CREATE TABLE a (id TEXT)"),
            normalize_sql("CREATE TABLE a(id TEXT)")
        );
        // Multi-byte content survives byte-oriented scanning.
        assert_eq!(normalize_sql("SELECT 'ünïcödé' -- ü\n"), "SELECT 'ünïcödé'");
    }

    #[test]
    fn normalization_preserves_literals_and_quoted_identifiers_verbatim() {
        // `--` and `/*` inside string literals are not comments.
        assert_eq!(
            normalize_sql("SELECT '-- not a comment'"),
            "SELECT '-- not a comment'"
        );
        assert_eq!(
            normalize_sql("SELECT '/* nor */ this'"),
            "SELECT '/* nor */ this'"
        );
        // `''` escapes a quote; whitespace inside stays.
        assert_eq!(
            normalize_sql("SELECT 'it''s  -- still\tone' -- gone"),
            "SELECT 'it''s  -- still\tone'"
        );
        // Quoted identifiers, all three SQLite styles.
        assert_eq!(
            normalize_sql("SELECT \"a -- b\"\"c\""),
            "SELECT \"a -- b\"\"c\""
        );
        assert_eq!(normalize_sql("SELECT `a -- b`"), "SELECT `a -- b`");
        assert_eq!(normalize_sql("SELECT [a -- b]"), "SELECT [a -- b]");
        // Dollar quoting, anonymous and tagged; the body keeps its comments.
        assert_eq!(
            normalize_sql("AS $$\n  -- inside\n  RETURN 1;\n$$;"),
            "AS $$\n  -- inside\n  RETURN 1;\n$$;"
        );
        assert_eq!(
            normalize_sql("AS $fn$ a $$ -- b $fn$ -- c"),
            "AS $fn$ a $$ -- b $fn$"
        );
        // A `$` continuing an identifier is not a tag.
        assert_eq!(normalize_sql("SELECT a$b$ -- c"), "SELECT a$b$");
        // E-strings: a backslash-escaped quote does not end the string.
        assert_eq!(
            normalize_sql("SELECT E'a\\'b -- c' -- d"),
            "SELECT E'a\\'b -- c'"
        );
        assert_eq!(normalize_sql("SELECT e'x\\\\' -- d"), "SELECT e'x\\\\'");
        // `CASE'x'`: the E continues an identifier, so it is a plain string.
        assert_eq!(normalize_sql("CASE'a\\' -- x"), "CASE'a\\'");
        // Unterminated literal: the rest of the file is the literal.
        assert_eq!(normalize_sql("SELECT 'open -- x\n"), "SELECT 'open -- x\n");
    }

    #[test]
    fn checksum_is_stable_under_comment_edits_only() {
        let a = "CREATE TABLE a (id TEXT); -- v1\n";
        let b = "/* v2 */\nCREATE TABLE a (id TEXT);\n";
        let c = "CREATE TABLE a (id TEXT, x INT); -- v1\n";
        assert_eq!(checksum(a), checksum(b));
        assert_ne!(checksum(a), checksum(c));
        assert_eq!(checksum_hex(a), hex::encode(checksum(a)));
        assert_eq!(checksum_hex(a).len(), CHECKSUM_LEN * 2);
        // Sanity: the recorded checksum is not SQLx's raw-byte one.
        #[cfg(feature = "runner")]
        {
            let raw = Migration::new(
                1,
                Cow::Borrowed("test"),
                MigrationType::Simple,
                Cow::Borrowed(a),
                false,
            );
            assert_ne!(checksum(a).as_slice(), raw.checksum.as_ref());
        }
    }
}
