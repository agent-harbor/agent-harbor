// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider model catalog, `world-data/providers/<provider>.toml`
//! (schema `provider-models`; `specs/ah-lib/ah-lib-overview.md` § 5,
//! "Provider model catalogs").
//!
//! One file per upstream LLM provider: its current models, each with its
//! price, and the models filling each model tier (`fast`, `balanced`,
//! `strongest`) in order of preference. Every fact (a model, a price, a tier)
//! carries the date it was last checked (`as-of`) and where it was read
//! (`source`). Version 1:
//!
//! ```toml
//! schema = "provider-models"
//! schema-version = 1
//! provider = "openai"              # the file's stem
//! display-name = "OpenAI"          # optional
//! refresh-interval-days = 30
//!
//! [[models]]
//! id = "gpt-6-luna"
//! aliases = []                     # optional: other names for the model
//! description = "…"                # optional
//! as-of = 2026-12-08
//! source = "…"
//! note = "…"                       # optional, on every fact
//!
//! [models.price]                   # optional; USD per million tokens
//! input = 0.10
//! cached-input = 0.01              # optional
//! cache-write = 0.125              # optional
//! output = 0.50
//! as-of = 2026-12-08
//! source = "https://…"
//!
//! [tiers.fast]                     # also `balanced`, `strongest`; optional
//! models = ["gpt-6-luna"]          # ids or aliases, in order of preference
//! as-of = 2026-12-08
//! source = "…"
//! ```
//!
//! Keys a version-1 reader does not know are ignored, so a later optional key
//! keeps the version (the contract's compatibility rule).
//!
//! Which of a tier's models an agent version can select is not world data: it
//! is the agent's static capability record, and the tier resolver of the
//! Shared Agent Configuration limits [`ProviderCatalog::tier`] to it
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
//! reasoning effort).

use std::collections::BTreeSet;
use std::fmt;

use ah_lib_loader::AhLib;
use serde::Deserialize;

use crate::{FactDate, WorldDataKind, WorldDataLoad, load_world_data};

/// The schema identifier of a provider model catalog.
pub const PROVIDER_MODELS_SCHEMA: &str = "provider-models";

/// The ah-lib directory of the provider model catalogs.
pub const PROVIDERS_DIR: &str = "world-data/providers";

/// A model tier (`Session-Settings.md` § Model and reasoning effort).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelTier {
    /// `fast`
    Fast,
    /// `balanced`
    Balanced,
    /// `strongest`
    Strongest,
}

impl ModelTier {
    /// Every tier, in the order the specification lists them.
    pub const ALL: [ModelTier; 3] = [ModelTier::Fast, ModelTier::Balanced, ModelTier::Strongest];

    /// The tier's name as configuration and catalogs spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Strongest => "strongest",
        }
    }

    /// The tier named `name`, if it is one.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tier| tier.as_str() == name)
    }
}

impl fmt::Display for ModelTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// When a fact was last checked and where it was read.
#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    /// The date it was last checked.
    pub as_of: FactDate,
    /// Where it was read: a URL, or the installed artifact it came from.
    pub source: String,
    /// A qualification of the fact, if any.
    pub note: Option<String>,
}

/// A model's price, USD per million tokens.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPrice {
    /// Uncached input tokens.
    pub input: f64,
    /// Input tokens read from the provider's prompt cache, when published.
    pub cached_input: Option<f64>,
    /// Input tokens written to the prompt cache, when charged separately.
    pub cache_write: Option<f64>,
    /// Output tokens.
    pub output: f64,
    /// When and where the price was read.
    pub fact: Fact,
}

/// One of the provider's current models.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderModel {
    /// The model's identifier.
    pub id: String,
    /// Other names the model is selected by (Claude Code's `haiku`).
    pub aliases: Vec<String>,
    /// A short description, if the source gives one.
    pub description: Option<String>,
    /// When and where the model was seen.
    pub fact: Fact,
    /// Its price, when a source for it was found.
    pub price: Option<ModelPrice>,
}

impl ProviderModel {
    /// Whether `name` is this model's id or one of its aliases.
    pub fn is_named(&self, name: &str) -> bool {
        self.id == name || self.aliases.iter().any(|alias| alias == name)
    }
}

/// The models filling one tier, in order of preference.
#[derive(Clone, Debug, PartialEq)]
pub struct TierModels {
    /// Model ids or aliases, most preferred first; each names a model of the
    /// catalog.
    pub models: Vec<String>,
    /// When and where the assignment was made.
    pub fact: Fact,
}

/// One provider's model catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderCatalog {
    /// The provider (`openai`, `anthropic`, `google`), as the file is named.
    pub provider: String,
    /// The provider's display name, if given.
    pub display_name: Option<String>,
    /// How often the catalog's facts must be rechecked, in days.
    pub refresh_interval_days: u32,
    /// The provider's current models.
    pub models: Vec<ProviderModel>,
    tiers: Vec<(ModelTier, TierModels)>,
}

impl ProviderCatalog {
    /// The model named `name` (its id or an alias).
    pub fn model(&self, name: &str) -> Option<&ProviderModel> {
        self.models.iter().find(|model| model.is_named(name))
    }

    /// The models filling `tier`, if the catalog assigns it.
    pub fn tier(&self, tier: ModelTier) -> Option<&TierModels> {
        self.tiers.iter().find(|(named, _)| *named == tier).map(|(_, models)| models)
    }

    /// Every fact of the catalog with a label naming it (`model gpt-6-luna`,
    /// `price of gpt-6-luna`, `tier fast`), for the freshness check.
    pub fn facts(&self) -> Vec<(String, &Fact)> {
        let mut facts = Vec::new();
        for model in &self.models {
            facts.push((format!("model {}", model.id), &model.fact));
            if let Some(price) = &model.price {
                facts.push((format!("price of {}", model.id), &price.fact));
            }
        }
        for (tier, models) in &self.tiers {
            facts.push((format!("tier {tier}"), &models.fact));
        }
        facts
    }
}

/// The ah-lib path of `provider`'s catalog, or `None` when `provider` is not
/// a catalog name (lowercase ASCII letters, digits and `-`, starting with a
/// letter or digit), so a provider taken from user configuration cannot name
/// a path outside the catalog directory.
pub fn provider_catalog_asset(provider: &str) -> Option<String> {
    let valid = provider
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && provider
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    valid.then(|| format!("{PROVIDERS_DIR}/{provider}.toml"))
}

/// Read `provider`'s catalog through `ah_lib`'s overlay chain
/// ([`load_world_data`]). `None` when `provider` is not a catalog name
/// ([`provider_catalog_asset`]).
pub fn load_provider_catalog(
    ah_lib: &AhLib,
    provider: &str,
) -> Option<WorldDataLoad<ProviderCatalog>> {
    let asset = provider_catalog_asset(provider)?;
    Some(load_world_data(ah_lib, &asset))
}

/// The providers with a catalog anywhere in `ah_lib`'s chain or embedded in
/// this binary (the bottom of every world-data read, [`load_world_data`]),
/// sorted.
pub fn provider_catalogs(ah_lib: &AhLib) -> Vec<String> {
    let mut files = ah_lib.list_category(PROVIDERS_DIR);
    files.extend(AhLib::embedded().list_category(PROVIDERS_DIR));
    files
        .into_iter()
        .filter_map(|file| file.strip_suffix(".toml").map(str::to_string))
        .filter(|provider| provider_catalog_asset(provider).is_some())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl WorldDataKind for ProviderCatalog {
    const SCHEMA: &'static str = PROVIDER_MODELS_SCHEMA;
    const SUPPORTED_VERSIONS: &'static [u32] = &[1];

    fn from_text(version: u32, name: &str, text: &str) -> Result<Self, String> {
        match version {
            1 => {
                let raw: CatalogV1 = toml::from_str(text).map_err(|error| {
                    // The message without the source excerpt `Display` adds,
                    // and the line it points at.
                    match error.span() {
                        Some(span) => {
                            let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                            format!("{} (line {line})", error.message())
                        }
                        None => error.message().to_string(),
                    }
                })?;
                raw.check(name)
            }
            other => Err(format!("schema version {other} has no reader")),
        }
    }
}

// ---------------------------------------------------------------------------
// Version 1, as written in the file. Unknown keys are ignored (no
// `deny_unknown_fields`), per the contract's compatibility rule.

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct CatalogV1 {
    provider: String,
    display_name: Option<String>,
    refresh_interval_days: u32,
    #[serde(default)]
    models: Vec<ModelV1>,
    #[serde(default)]
    tiers: TiersV1,
}

/// The `as-of`, `source` and `note` keys every fact carries. Written out in
/// each fact's table rather than `#[serde(flatten)]`ed, which would route the
/// TOML date through serde's buffered content.
struct FactV1 {
    as_of: toml::value::Datetime,
    source: String,
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ModelV1 {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    description: Option<String>,
    as_of: toml::value::Datetime,
    source: String,
    note: Option<String>,
    price: Option<PriceV1>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct PriceV1 {
    input: f64,
    cached_input: Option<f64>,
    cache_write: Option<f64>,
    output: f64,
    as_of: toml::value::Datetime,
    source: String,
    note: Option<String>,
}

#[derive(Default, Deserialize)]
struct TiersV1 {
    fast: Option<TierV1>,
    balanced: Option<TierV1>,
    strongest: Option<TierV1>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TierV1 {
    models: Vec<String>,
    as_of: toml::value::Datetime,
    source: String,
    note: Option<String>,
}

impl FactV1 {
    fn check(self, what: &str) -> Result<Fact, String> {
        let as_of = FactDate::from_toml(&self.as_of)
            .ok_or_else(|| format!("{what}: `as-of` {} is not a date", self.as_of))?;
        if self.source.trim().is_empty() {
            return Err(format!("{what}: `source` is empty"));
        }
        Ok(Fact {
            as_of,
            source: self.source,
            note: self.note,
        })
    }
}

impl CatalogV1 {
    /// The checks the schema states beyond the types: the file is named after
    /// its provider, names are unique, prices are non-negative numbers, and
    /// every tier names models of the catalog.
    fn check(self, name: &str) -> Result<ProviderCatalog, String> {
        if self.provider != name {
            return Err(format!(
                "`provider` is `{}` but the file is named `{name}.toml`",
                self.provider
            ));
        }
        if self.refresh_interval_days == 0 {
            return Err("`refresh-interval-days` must be at least 1".to_string());
        }
        let mut names = BTreeSet::new();
        let mut models = Vec::with_capacity(self.models.len());
        for model in self.models {
            if model.id.trim().is_empty() {
                return Err("a model has an empty `id`".to_string());
            }
            for model_name in std::iter::once(&model.id).chain(&model.aliases) {
                if model_name.trim().is_empty() {
                    return Err(format!("model {}: an alias is empty", model.id));
                }
                if !names.insert(model_name.clone()) {
                    return Err(format!("the model name `{model_name}` is used twice"));
                }
            }
            let what = format!("model {}", model.id);
            let price = match model.price {
                None => None,
                Some(price) => Some(price.check(&model.id)?),
            };
            let fact = FactV1 {
                as_of: model.as_of,
                source: model.source,
                note: model.note,
            };
            models.push(ProviderModel {
                fact: fact.check(&what)?,
                id: model.id,
                aliases: model.aliases,
                description: model.description,
                price,
            });
        }
        let mut tiers = Vec::new();
        for (tier, raw) in [
            (ModelTier::Fast, self.tiers.fast),
            (ModelTier::Balanced, self.tiers.balanced),
            (ModelTier::Strongest, self.tiers.strongest),
        ] {
            let Some(raw) = raw else { continue };
            if raw.models.is_empty() {
                return Err(format!("tier {tier} names no model"));
            }
            let mut seen = BTreeSet::new();
            for model_name in &raw.models {
                if !names.contains(model_name) {
                    return Err(format!(
                        "tier {tier} names `{model_name}`, which is not a model of the catalog"
                    ));
                }
                if !seen.insert(model_name) {
                    return Err(format!("tier {tier} names `{model_name}` twice"));
                }
            }
            let fact = FactV1 {
                as_of: raw.as_of,
                source: raw.source,
                note: raw.note,
            };
            tiers.push((
                tier,
                TierModels {
                    fact: fact.check(&format!("tier {tier}"))?,
                    models: raw.models,
                },
            ));
        }
        Ok(ProviderCatalog {
            provider: self.provider,
            display_name: self.display_name,
            refresh_interval_days: self.refresh_interval_days,
            models,
            tiers,
        })
    }
}

impl PriceV1 {
    fn check(self, model: &str) -> Result<ModelPrice, String> {
        let what = format!("price of {model}");
        for (key, value) in [
            ("input", Some(self.input)),
            ("cached-input", self.cached_input),
            ("cache-write", self.cache_write),
            ("output", Some(self.output)),
        ] {
            match value {
                Some(value) if !(value.is_finite() && value >= 0.0) => {
                    return Err(format!(
                        "{what}: `{key}` {value} is not a non-negative number"
                    ));
                }
                _ => {}
            }
        }
        Ok(ModelPrice {
            input: self.input,
            cached_input: self.cached_input,
            cache_write: self.cache_write,
            output: self.output,
            fact: FactV1 {
                as_of: self.as_of,
                source: self.source,
                note: self.note,
            }
            .check(&what)?,
        })
    }
}
