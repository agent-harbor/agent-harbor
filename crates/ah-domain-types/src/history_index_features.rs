// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[history] index-features`: which indexing and search features a history
//! store builds (`specs/Encrypted-Chat-History-Database.md`, "The
//! coding-session index moves onto FTS5", "Index features are
//! configurable").
//!
//! - `words`: stemmed words, phrases and short words. Always on; listing it
//!   is allowed and changes nothing.
//! - `identifier-parts`: camelCase, PascalCase, snake_case, kebab-case,
//!   dotted and path terms indexed as their parts as well, so
//!   `SessionArchive` is found by `session` and by `archive`.
//! - `vocabulary-trigrams`: a trigram index over the distinct indexed words,
//!   for substrings inside words, typo tolerance and did-you-mean.
//! - `full-trigrams`: a trigram index over all the text, for substrings
//!   anywhere (inside identifiers and paths too).
//!
//! One type serves the configuration (`ah_config_types::history`), the server
//! configuration and the stores (`ah_local_db::history`), so the spelling
//! cannot drift between them. The default is words and full trigrams,
//! option (b), which the operator chose on FSA13's re-run (2026-11-29;
//! `specs/Encrypted-Chat-History-Database.md`, "The default is option (b)").

use serde::{Deserialize, Serialize};

/// One indexing feature (see the module documentation).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryIndexFeature {
    /// Stemmed words (always on).
    Words,
    /// Identifier parts as an extra token stream.
    IdentifierParts,
    /// Trigrams of the distinct indexed words.
    VocabularyTrigrams,
    /// Trigrams of all the text.
    FullTrigrams,
}

impl HistoryIndexFeature {
    /// Every feature, in the order a listing names them.
    pub const ALL: [Self; 4] = [
        Self::Words,
        Self::IdentifierParts,
        Self::VocabularyTrigrams,
        Self::FullTrigrams,
    ];

    /// The configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Words => "words",
            Self::IdentifierParts => "identifier-parts",
            Self::VocabularyTrigrams => "vocabulary-trigrams",
            Self::FullTrigrams => "full-trigrams",
        }
    }
}

impl std::fmt::Display for HistoryIndexFeature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for HistoryIndexFeature {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|feature| feature.as_str() == value).ok_or_else(|| {
            format!(
                "[history] index-features: unknown feature {value:?} (expected one of \
                 \"words\", \"identifier-parts\", \"vocabulary-trigrams\", \"full-trigrams\")"
            )
        })
    }
}

/// The features a store builds. `words` is always on, so only the optional
/// three are fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HistoryIndexFeatures {
    pub identifier_parts: bool,
    pub vocabulary_trigrams: bool,
    pub full_trigrams: bool,
}

impl Default for HistoryIndexFeatures {
    /// Words and full trigrams: option (b), the operator's default
    /// (2026-11-29). It answers every query class, substrings inside
    /// identifiers and paths included.
    fn default() -> Self {
        Self {
            identifier_parts: false,
            vocabulary_trigrams: false,
            full_trigrams: true,
        }
    }
}

impl HistoryIndexFeatures {
    /// Words only.
    pub const WORDS_ONLY: Self = Self {
        identifier_parts: false,
        vocabulary_trigrams: false,
        full_trigrams: false,
    };

    /// Every feature.
    pub const ALL: Self = Self {
        identifier_parts: true,
        vocabulary_trigrams: true,
        full_trigrams: true,
    };

    /// The features `names` lists; `words` is implied.
    pub fn from_features(names: &[HistoryIndexFeature]) -> Self {
        let mut features = Self::WORDS_ONLY;
        for name in names {
            match name {
                HistoryIndexFeature::Words => {}
                HistoryIndexFeature::IdentifierParts => features.identifier_parts = true,
                HistoryIndexFeature::VocabularyTrigrams => features.vocabulary_trigrams = true,
                HistoryIndexFeature::FullTrigrams => features.full_trigrams = true,
            }
        }
        features
    }

    /// Whether `feature` is on.
    pub const fn has(self, feature: HistoryIndexFeature) -> bool {
        match feature {
            HistoryIndexFeature::Words => true,
            HistoryIndexFeature::IdentifierParts => self.identifier_parts,
            HistoryIndexFeature::VocabularyTrigrams => self.vocabulary_trigrams,
            HistoryIndexFeature::FullTrigrams => self.full_trigrams,
        }
    }

    /// The features that are on, `words` first.
    pub fn features(self) -> Vec<HistoryIndexFeature> {
        HistoryIndexFeature::ALL
            .into_iter()
            .filter(|feature| self.has(*feature))
            .collect()
    }

    /// The canonical spelling a store records: the features joined by `,`.
    pub fn to_canonical(self) -> String {
        self.features()
            .iter()
            .map(|feature| feature.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The inverse of [`Self::to_canonical`].
    ///
    /// # Errors
    ///
    /// An unknown feature name.
    pub fn parse_canonical(value: &str) -> Result<Self, String> {
        let names = value
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::parse)
            .collect::<Result<Vec<HistoryIndexFeature>, String>>()?;
        Ok(Self::from_features(&names))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_round_trip() {
        for feature in HistoryIndexFeature::ALL {
            assert_eq!(feature.as_str().parse::<HistoryIndexFeature>(), Ok(feature));
            assert_eq!(
                serde_json::to_value(feature).expect("serialize"),
                serde_json::Value::String(feature.as_str().to_string())
            );
        }
        assert!("trigrams".parse::<HistoryIndexFeature>().is_err());
    }

    #[test]
    fn words_are_implied_and_the_default_keeps_full_trigrams() {
        let default = HistoryIndexFeatures::default();
        assert_eq!(default.to_canonical(), "words,full-trigrams");
        assert!(default.has(HistoryIndexFeature::Words));
        assert_eq!(
            HistoryIndexFeatures::from_features(&[]),
            HistoryIndexFeatures::WORDS_ONLY
        );
        assert_eq!(HistoryIndexFeatures::WORDS_ONLY.to_canonical(), "words");
        for features in [
            HistoryIndexFeatures::WORDS_ONLY,
            HistoryIndexFeatures::default(),
            HistoryIndexFeatures::ALL,
        ] {
            assert_eq!(
                HistoryIndexFeatures::parse_canonical(&features.to_canonical()),
                Ok(features)
            );
        }
        assert!(HistoryIndexFeatures::parse_canonical("words,typo").is_err());
    }
}
