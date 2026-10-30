// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `Classified<T>` rule for vocabulary a provider owns.
//!
//! AH closes over the variants it knows (`Known`). Any other string the
//! provider sends is kept verbatim (`Unknown`), so a new SKU or tier never
//! disappears and never turns into a default. See "Data model" in
//! specs/Subscription-Model.md.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A closed vocabulary AH knows, with the strings each variant is reported as.
///
/// The first label of each variant is canonical: it is what serialisation
/// writes. Matching is ASCII case-insensitive and ignores surrounding
/// whitespace, because providers change capitalisation between endpoints.
pub trait Vocabulary: Copy + PartialEq + Sized + 'static {
    /// Every known variant with the labels the provider uses for it.
    const TABLE: &'static [(Self, &'static [&'static str])];

    /// The canonical label of this variant.
    ///
    /// Panics only if `TABLE` omits this variant. The table is checked by each
    /// vocabulary's own test, so a missing row is caught before release.
    fn canonical(&self) -> &'static str {
        Self::TABLE
            .iter()
            .find(|(variant, _)| variant == self)
            .map(|(_, labels)| labels[0])
            .expect("every Vocabulary variant has a TABLE row")
    }
}

/// A provider-owned value: a known variant, or the provider's own string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classified<T> {
    /// A variant of the closed vocabulary.
    Known(T),
    /// A string the vocabulary does not know, kept exactly as the provider sent it.
    Unknown(String),
}

impl<T: Vocabulary> Classified<T> {
    /// Classify one raw string. A string that matches no label is `Unknown`
    /// with the string unchanged, including the empty string.
    pub fn from_raw(raw: &str) -> Self {
        match lookup::<T>(raw) {
            Some(variant) => Self::Known(variant),
            None => Self::Unknown(raw.to_string()),
        }
    }

    /// Classify the strings a provider reports for one value (display name,
    /// SKU, enum string, …). Blank candidates are ignored. The first
    /// candidate that matches a known label wins; with no match the first
    /// non-blank candidate is kept verbatim. `None` when every candidate is blank.
    pub fn from_candidates(candidates: &[&str]) -> Option<Self> {
        let mut first_unknown: Option<&str> = None;
        for raw in candidates.iter().copied().filter(|raw| !raw.trim().is_empty()) {
            if let Some(variant) = lookup::<T>(raw) {
                return Some(Self::Known(variant));
            }
            first_unknown.get_or_insert(raw);
        }
        first_unknown.map(|raw| Self::Unknown(raw.to_string()))
    }

    /// The known variant, if any.
    pub fn known(&self) -> Option<T> {
        match self {
            Self::Known(variant) => Some(*variant),
            Self::Unknown(_) => None,
        }
    }
}

/// Find the variant whose labels include `raw`, under the matching rule of [`Vocabulary`].
fn lookup<T: Vocabulary>(raw: &str) -> Option<T> {
    let needle = normalise(raw);
    if needle.is_empty() {
        return None;
    }
    T::TABLE
        .iter()
        .find(|(_, labels)| labels.iter().any(|label| normalise(label) == needle))
        .map(|(variant, _)| *variant)
}

fn normalise(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

impl<T: Vocabulary> Serialize for Classified<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Known(variant) => serializer.serialize_str(variant.canonical()),
            Self::Unknown(raw) => serializer.serialize_str(raw),
        }
    }
}

impl<'de, T: Vocabulary> Deserialize<'de> for Classified<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_raw(&raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Colour {
        Red,
        Blue,
    }

    impl Vocabulary for Colour {
        const TABLE: &'static [(Self, &'static [&'static str])] = &[
            (Colour::Red, &["red", "crimson"]),
            (Colour::Blue, &["blue"]),
        ];
    }

    #[test]
    fn known_label_matches_case_insensitively_and_trimmed() {
        assert_eq!(
            Classified::<Colour>::from_raw(" RED "),
            Classified::Known(Colour::Red)
        );
        assert_eq!(
            Classified::<Colour>::from_raw("crimson"),
            Classified::Known(Colour::Red)
        );
    }

    #[test]
    fn unknown_string_is_kept_verbatim_including_case_and_spaces() {
        assert_eq!(
            Classified::<Colour>::from_raw("  Teal Plus  "),
            Classified::Unknown("  Teal Plus  ".to_string())
        );
    }

    #[test]
    fn empty_string_is_unknown_not_known() {
        assert_eq!(
            Classified::<Colour>::from_raw(""),
            Classified::Unknown(String::new())
        );
        assert_eq!(
            Classified::<Colour>::from_raw("   "),
            Classified::Unknown("   ".to_string())
        );
    }

    #[test]
    fn candidates_prefer_any_known_label_over_earlier_unknown() {
        let got = Classified::<Colour>::from_candidates(&["Teal", "", "blue"]);
        assert_eq!(got, Some(Classified::Known(Colour::Blue)));
    }

    #[test]
    fn candidates_keep_first_non_blank_unknown() {
        let got = Classified::<Colour>::from_candidates(&["  ", "Teal", "Cyan"]);
        assert_eq!(got, Some(Classified::Unknown("Teal".to_string())));
    }

    #[test]
    fn candidates_all_blank_is_none() {
        assert_eq!(Classified::<Colour>::from_candidates(&["", "  "]), None);
        assert_eq!(Classified::<Colour>::from_candidates(&[]), None);
    }

    #[test]
    fn serialises_known_as_canonical_label_and_unknown_verbatim() {
        let known = serde_json::to_string(&Classified::Known(Colour::Red)).unwrap();
        assert_eq!(known, "\"red\"");
        let crimson: Classified<Colour> = serde_json::from_str("\"CRIMSON\"").unwrap();
        assert_eq!(serde_json::to_string(&crimson).unwrap(), "\"red\"");
        let unknown: Classified<Colour> = serde_json::from_str("\"Teal Plus\"").unwrap();
        assert_eq!(serde_json::to_string(&unknown).unwrap(), "\"Teal Plus\"");
    }

    #[test]
    fn known_helper_returns_variant_only_when_known() {
        assert_eq!(
            Classified::<Colour>::from_raw("blue").known(),
            Some(Colour::Blue)
        );
        assert_eq!(Classified::<Colour>::from_raw("teal").known(), None);
    }
}
