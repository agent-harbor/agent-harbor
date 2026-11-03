// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Variant recognition (`specs/Account-Limits-Dashboard.md` § Collector
//! health, "Variant recognition"; milestone AL19 brings the framework and its
//! first users, the agent screens of [`crate::screens`]; AL24 applies it to
//! the browser and body parsers).
//!
//! A **variant** is one known shape of a surface: a screen layout of an agent
//! version, a form of a response body, a version of a page. A parser declares
//! its variants as a static list of [`Variant`]s, each with an id, a
//! structural recogniser and a parse function, and reads its input through
//! [`read_variant`], which applies the spec's rules:
//!
//! 1. **Declared**: the list is static, and each id is registered for its
//!    surface in `ah_breakage_report::registry` (grammar
//!    `^[a-z][a-z0-9_]{0,23}$`, checked by [`is_variant_id`]).
//! 2. **Recognised by structure**: a recogniser looks only at anchors (fixed
//!    labels, layout markers, which JSON members exist), never at a value.
//! 3. **Exactly one**: no match, or more than one, is
//!    [`VariantError::UnknownVariant`]; an ambiguity is never resolved by
//!    list order.
//! 4. **Then parsed strictly**: a recognised variant whose parse fails is
//!    [`VariantError::Parse`] with the field class and the variant id.
//! 5. **No partial reading**: a parse function returns the whole reading or
//!    an error; the caller records nothing on an error.
//!
//! The errors carry only fixed identifiers, never the input, so an error can
//! be logged or reported without leaking a screen or a body.

use std::fmt;

use ah_breakage_report::FieldChange;

/// The class of a strict parse failure (spec § Variant recognition, rule 4),
/// the `error_class` a breakage report names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldClass {
    /// A field the variant requires is absent.
    MissingField,
    /// A field is present with the wrong type or an unparseable form.
    TypeMismatch,
    /// A field parsed but its value is outside the range the variant allows.
    OutOfRange,
}

impl FieldClass {
    /// The stored and reported spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            FieldClass::MissingField => "missing_field",
            FieldClass::TypeMismatch => "type_mismatch",
            FieldClass::OutOfRange => "out_of_range",
        }
    }
}

impl fmt::Display for FieldClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why an input could not be read through its variants. Holds identifiers
/// only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VariantError {
    /// No known variant matched, or more than one did (rule 3). The ids of
    /// the matching variants are kept for the ambiguous case (empty when none
    /// matched).
    #[error("no single known variant matches (matched: {matched:?})")]
    UnknownVariant {
        /// The ids of every variant whose recogniser matched.
        matched: Vec<&'static str>,
    },
    /// The recognised variant's strict parse failed (rule 4).
    #[error("variant {variant} did not parse ({class})")]
    Parse {
        /// The variant that was recognised.
        variant: &'static str,
        /// What kind of field failed.
        class: FieldClass,
        /// The expected member that failed, when the parse function names
        /// it (the body parsers do, milestone AL22): a path built from the
        /// parser's own member names ([`ah_breakage_report::FieldPath`]),
        /// what the parser expected there and the JSON type it found, never
        /// a value. `None` for a parser that knows only the class.
        field: Option<FieldChange>,
    },
}

/// A strict parse failure as a parse function reports it: the class, and the
/// expected member that failed when the parser can name it (see
/// [`VariantError::Parse`]). A function that knows only the class returns a
/// [`FieldClass`], which converts into this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseFailure {
    /// What kind of field failed.
    pub class: FieldClass,
    /// The expected member that failed, when known.
    pub field: Option<FieldChange>,
}

impl From<FieldClass> for ParseFailure {
    fn from(class: FieldClass) -> Self {
        ParseFailure { class, field: None }
    }
}

impl VariantError {
    /// The `error_class` of a breakage report and of a drift outcome:
    /// `unknown_variant`, or the field class of a parse failure.
    pub fn error_class(&self) -> &'static str {
        match self {
            VariantError::UnknownVariant { .. } => "unknown_variant",
            VariantError::Parse { class, .. } => class.as_str(),
        }
    }

    /// The variant a report names: the recognised one, or `unknown`.
    pub fn variant(&self) -> &'static str {
        match self {
            VariantError::UnknownVariant { .. } => UNKNOWN_VARIANT,
            VariantError::Parse { variant, .. } => variant,
        }
    }
}

/// The variant id of an input no known variant matched (the registry's
/// implicit `unknown` variant).
pub const UNKNOWN_VARIANT: &str = "unknown";

/// One known shape of a surface over input `I`, producing `O`. Its parse
/// function fails with `E`: a [`FieldClass`] (the default), or a
/// [`ParseFailure`] that also names the member that failed.
pub struct Variant<I: ?Sized, O, E = FieldClass> {
    /// The id, registered for the surface in the breakage registry.
    pub id: &'static str,
    /// Whether `input` has this variant's anchors. Must not read values.
    pub recognise: fn(&I) -> bool,
    /// The strict parse of an input this variant recognised.
    pub parse: fn(&I) -> Result<O, E>,
}

impl<I: ?Sized, O, E> fmt::Debug for Variant<I, O, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Variant").field("id", &self.id).finish_non_exhaustive()
    }
}

/// Read `input` through `variants` (module docs, rules 2-5): exactly one
/// recogniser must match, and its parse must succeed. Returns the variant id
/// and the reading.
pub fn read_variant<I: ?Sized, O, E: Into<ParseFailure>>(
    variants: &[Variant<I, O, E>],
    input: &I,
) -> Result<(&'static str, O), VariantError> {
    let matched: Vec<&Variant<I, O, E>> =
        variants.iter().filter(|variant| (variant.recognise)(input)).collect();
    match matched.as_slice() {
        [only] => (only.parse)(input).map(|reading| (only.id, reading)).map_err(|failure| {
            let ParseFailure { class, field } = failure.into();
            VariantError::Parse {
                variant: only.id,
                class,
                field,
            }
        }),
        _ => Err(VariantError::UnknownVariant {
            matched: matched.iter().map(|variant| variant.id).collect(),
        }),
    }
}

/// The ids of the variants whose recogniser matches `input`, in list order.
/// Tests use it to prove that each known fixture matches exactly one.
pub fn matching_variants<I: ?Sized, O, E>(
    variants: &[Variant<I, O, E>],
    input: &I,
) -> Vec<&'static str> {
    variants
        .iter()
        .filter(|variant| (variant.recognise)(input))
        .map(|variant| variant.id)
        .collect()
}

/// Whether `id` follows the registry's variant grammar
/// `^[a-z][a-z0-9_]{0,23}$` and is not the reserved `unknown`.
pub fn is_variant_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 24
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
        && id != UNKNOWN_VARIANT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn starts_a(input: &str) -> bool {
        input.starts_with('a')
    }
    fn starts_ab(input: &str) -> bool {
        input.starts_with("ab")
    }
    fn ends_z(input: &str) -> bool {
        input.ends_with('z')
    }
    fn length(input: &str) -> Result<usize, FieldClass> {
        if input.len() > 3 {
            Ok(input.len())
        } else {
            Err(FieldClass::MissingField)
        }
    }

    const VARIANTS: &[Variant<str, usize>] = &[
        Variant {
            id: "starts_a",
            recognise: starts_a,
            parse: length,
        },
        Variant {
            id: "ends_z",
            recognise: ends_z,
            parse: length,
        },
    ];

    #[test]
    fn exactly_one_recogniser_must_match() {
        assert_eq!(read_variant(VARIANTS, "abcd"), Ok(("starts_a", 4)));
        assert_eq!(read_variant(VARIANTS, "xyz_z"), Ok(("ends_z", 5)));
        let none = read_variant(VARIANTS, "xyy").expect_err("no match");
        assert_eq!(none.error_class(), "unknown_variant");
        assert_eq!(none.variant(), "unknown");
        // Two match: refused, never resolved by order.
        let both = read_variant(VARIANTS, "abcz").expect_err("ambiguous");
        assert_eq!(
            both,
            VariantError::UnknownVariant {
                matched: vec!["starts_a", "ends_z"]
            }
        );
        let overlapping: &[Variant<str, usize>] = &[
            Variant {
                id: "a",
                recognise: starts_a,
                parse: length,
            },
            Variant {
                id: "ab",
                recognise: starts_ab,
                parse: length,
            },
        ];
        assert_eq!(matching_variants(overlapping, "abcd"), vec!["a", "ab"]);
    }

    #[test]
    fn a_recognised_variant_that_does_not_parse_names_its_class() {
        let error = read_variant(VARIANTS, "abc").expect_err("too short");
        assert_eq!(
            error,
            VariantError::Parse {
                variant: "starts_a",
                class: FieldClass::MissingField,
                field: None,
            }
        );
        assert_eq!(error.error_class(), "missing_field");
        assert_eq!(error.variant(), "starts_a");
    }

    #[test]
    fn variant_ids_follow_the_registry_grammar() {
        assert!(is_variant_id("p_usage_v1"));
        assert!(is_variant_id("v1"));
        assert!(!is_variant_id("unknown"));
        assert!(!is_variant_id("V1"));
        assert!(!is_variant_id("1v"));
        assert!(!is_variant_id(""));
        assert!(!is_variant_id("abcdefghijklmnopqrstuvwxy"));
    }
}
