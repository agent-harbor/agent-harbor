// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The field path grammar (`specs/Breakage-Ingestion-API.md` § Field paths).
//!
//! A field path names a location in a parsed document by its structure only:
//!
//! ```text
//! path     = segment *( "." segment )          ; 1 to 8 segments, at most 160 bytes
//! segment  = base *( "[]" )                    ; "[]": any element of the array
//! base     = identifier / "*"                  ; "*": a dynamic map key
//!          / ""                                ; only in the first segment, and only
//!                                              ; before "[]" (a document that is an array)
//! identifier = ( ALPHA / "_" ) 0*63( ALPHA / DIGIT / "_" / "-" )
//! ```
//!
//! Nothing else can appear: no whitespace, quotes, slashes, `@`, `:`, `?`,
//! `#`, `=`, `%`, other brackets or non-ASCII byte. This module only checks
//! the grammar; [`crate::detectors`] then looks for data that fits it but is
//! not a field name.

/// The longest identifier a segment may hold, in bytes. Long enough for the
/// longest header name of the account limits header table
/// (`anthropic-ratelimit-unified-overage-surpassed-threshold`, 55 bytes);
/// DS4 still refuses any single word longer than 24 characters.
pub const MAX_IDENTIFIER_BYTES: usize = 64;

/// The array-element marker that follows a segment's base.
pub const ARRAY_MARKER: &str = "[]";

/// The dynamic map key segment.
pub const DYNAMIC_KEY: &str = "*";

/// Why a string is not a field path, in the order the checks run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathFault {
    /// Longer than [`crate::MAX_FIELD_PATH_BYTES`].
    TooLong,
    /// A byte outside the path alphabet (`A-Z a-z 0-9 _ - . [ ] *`).
    InvalidCharset,
    /// Only alphabet bytes, but not a path: an empty segment, more than
    /// [`crate::MAX_FIELD_PATH_SEGMENTS`] segments, a base starting with a
    /// digit or `-`, an index (`[0]`), a stray bracket, a `*` inside a name.
    InvalidStructure,
}

/// Whether `byte` is in the path alphabet.
fn in_alphabet(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'[' | b']' | b'*')
}

/// Whether `base` is an identifier.
pub fn is_identifier(base: &str) -> bool {
    let bytes = base.as_bytes();
    match bytes.split_first() {
        None => false,
        Some((first, rest)) => {
            bytes.len() <= MAX_IDENTIFIER_BYTES
                && (first.is_ascii_alphabetic() || *first == b'_')
                && rest
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }
    }
}

/// `segment` without its trailing `[]` markers, and how many it had.
pub fn split_array_markers(segment: &str) -> (&str, usize) {
    let mut base = segment;
    let mut markers = 0;
    while let Some(stripped) = base.strip_suffix(ARRAY_MARKER) {
        base = stripped;
        markers += 1;
    }
    (base, markers)
}

/// Check `path` against the grammar.
pub fn check_grammar(path: &str) -> Result<(), PathFault> {
    if path.len() > crate::MAX_FIELD_PATH_BYTES {
        return Err(PathFault::TooLong);
    }
    if !path.bytes().all(in_alphabet) {
        return Err(PathFault::InvalidCharset);
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.len() > crate::MAX_FIELD_PATH_SEGMENTS {
        return Err(PathFault::InvalidStructure);
    }
    for (index, segment) in segments.iter().enumerate() {
        let (base, markers) = split_array_markers(segment);
        let well_formed = match base {
            "" => index == 0 && markers > 0,
            DYNAMIC_KEY => true,
            _ => is_identifier(base),
        };
        if !well_formed {
            return Err(PathFault::InvalidStructure);
        }
    }
    Ok(())
}

/// The bases of `path`'s segments (each without its `[]` markers), with
/// whether the segment had markers. Splits on `.` only; callers check the
/// grammar first.
pub(crate) fn segments(path: &str) -> impl Iterator<Item = (&str, bool)> {
    path.split('.').map(|segment| {
        let (base, markers) = split_array_markers(segment);
        (base, markers > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_structural_paths() {
        for path in [
            "five_hour.utilization",
            "limits[].resets_at",
            "limits[].scope.model.display_name",
            "*.utilization",
            "*[].x",
            "[].name",
            "matrix[][]",
            "buckets[].remainingFraction",
            "anthropic-ratelimit-unified-overage-surpassed-threshold",
            "_private",
            "a.b.c.d.e.f.g.h",
        ] {
            assert_eq!(check_grammar(path), Ok(()), "{path}");
        }
    }

    #[test]
    fn refuses_what_is_not_a_path() {
        let cases: &[(&str, PathFault)] = &[
            ("a b", PathFault::InvalidCharset),
            ("a/b", PathFault::InvalidCharset),
            ("a@b", PathFault::InvalidCharset),
            ("a:b", PathFault::InvalidCharset),
            ("a?b=c", PathFault::InvalidCharset),
            ("a#b", PathFault::InvalidCharset),
            ("a%20", PathFault::InvalidCharset),
            ("\"a\"", PathFault::InvalidCharset),
            ("<b>", PathFault::InvalidCharset),
            ("caf\u{e9}", PathFault::InvalidCharset),
            ("", PathFault::InvalidStructure),
            ("a..b", PathFault::InvalidStructure),
            ("a.", PathFault::InvalidStructure),
            ("limits[0]", PathFault::InvalidStructure),
            ("limits[", PathFault::InvalidStructure),
            ("a]", PathFault::InvalidStructure),
            ("a*", PathFault::InvalidStructure),
            ("**", PathFault::InvalidStructure),
            ("1abc", PathFault::InvalidStructure),
            ("-abc", PathFault::InvalidStructure),
            ("a.[]", PathFault::InvalidStructure),
            ("a.b.c.d.e.f.g.h.i", PathFault::InvalidStructure),
        ];
        for (path, fault) in cases {
            assert_eq!(check_grammar(path), Err(*fault), "{path}");
        }
        assert_eq!(
            check_grammar(&"a".repeat(65)),
            Err(PathFault::InvalidStructure)
        );
        assert_eq!(check_grammar(&"a.".repeat(81)), Err(PathFault::TooLong));
    }

    #[test]
    fn splits_markers() {
        assert_eq!(split_array_markers("limits[][]"), ("limits", 2));
        assert_eq!(split_array_markers("*"), ("*", 0));
        let collected: Vec<_> = segments("a[].*.b").collect();
        assert_eq!(collected, [("a", true), ("*", false), ("b", false)]);
    }
}
