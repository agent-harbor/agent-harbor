// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The world-data loader (`specs/ah-lib/ah-lib-overview.md` § 5 "World
//! Data", AHLIB-AREQ1).
//!
//! World data is the part of ah-lib that Agent Harbor reads as data: facts
//! about the world outside Agent Harbor (the upstream providers' models and
//! prices) that change on the world's schedule. Each data kind is a directory
//! under `world-data/` with one schema, and every file names that schema and
//! its version:
//!
//! ```toml
//! schema = "provider-models"
//! schema-version = 1
//! ```
//!
//! [`load_world_data`] reads one file through the ah-lib overlay chain the
//! caller's [`AhLib`] was built from (the trusted configuration layers select
//! it; `specs/Configuration.md` § `[ah-lib]` Section), walking the chain from
//! the top: the first copy that parses, names the expected schema and carries
//! a version this crate reads is used. A copy that fails any of that is
//! refused, never guessed at, and the refusal is kept as a
//! [`WorldDataRefusal`] whose report line names the file, its schema and
//! version, the versions this Agent Harbor reads and the reason; the copy
//! below it stays in effect. The walk always ends at the copy embedded in the
//! release, even under a configured base, which replaces the embedded copy
//! for every other ah-lib asset.
//!
//! Nothing is cached: every call reads the files again, so a catalog replaced
//! in an overlay applies from its next use, with no rebuild or release.
//!
//! The one data kind defined today is the provider model catalog
//! ([`provider_models`], schema `provider-models`). Its freshness check
//! ([`freshness`]) reports a catalog holding a fact older than the catalog's
//! refresh interval; it never refuses one.

mod date;
pub mod freshness;
pub mod provider_models;

use std::fmt;

use ah_lib_loader::{AhLib, AssetTier};

pub use date::FactDate;
pub use freshness::{StaleCatalog, StaleFact, check_provider_catalog_freshness, stale_facts};
pub use provider_models::{
    ModelPrice, ModelTier, PROVIDER_MODELS_SCHEMA, PROVIDERS_DIR, ProviderCatalog, ProviderModel,
    TierModels, load_provider_catalog, provider_catalog_asset, provider_catalogs,
};

/// The ah-lib directory holding every world-data kind.
pub const WORLD_DATA_DIR: &str = "world-data";

/// The key naming a file's data kind.
const SCHEMA_KEY: &str = "schema";

/// The key naming the version of that kind's schema.
const SCHEMA_VERSION_KEY: &str = "schema-version";

/// One world-data kind: its schema identifier, the schema versions this build
/// reads, and how a file of a read version becomes typed data.
pub trait WorldDataKind: Sized {
    /// The `schema` every file of the kind names.
    const SCHEMA: &'static str;

    /// The `schema-version`s this build reads, ascending.
    const SUPPORTED_VERSIONS: &'static [u32];

    /// Build the typed data from a file's text, which is valid TOML naming
    /// [`Self::SCHEMA`] at `version`, one of [`Self::SUPPORTED_VERSIONS`].
    /// `name` is the file's stem (the provider, for a provider catalog). An
    /// `Err` names what is wrong, and the file is refused as invalid.
    ///
    /// The text, not a parsed `toml::Table`, is passed because a TOML date
    /// does not survive the round trip through `toml::Value` as a date.
    fn from_text(version: u32, name: &str, text: &str) -> Result<Self, String>;
}

/// One accepted world-data file.
#[derive(Clone, Debug)]
pub struct WorldDataFile<T> {
    /// The tier of the overlay chain it was read from.
    pub tier: AssetTier,
    /// Where it is: a path, or `embedded ah-lib`.
    pub location: String,
    /// Its `schema-version`.
    pub schema_version: u32,
    /// Its typed contents.
    pub data: T,
}

/// Why one copy of a world-data file was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    /// The file could not be read (I/O error or not UTF-8).
    Unreadable(String),
    /// The file is not valid TOML.
    NotToml(String),
    /// The file has no `schema` string.
    MissingSchema,
    /// The file names another data kind's schema.
    WrongSchema,
    /// The file has no integer `schema-version`.
    MissingVersion,
    /// The file's `schema-version` is not one this build reads.
    UnknownVersion,
    /// The file has a read version but does not match it.
    Invalid(String),
}

impl fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "it cannot be read: {error}"),
            Self::NotToml(error) => write!(f, "it is not valid TOML: {error}"),
            Self::MissingSchema => write!(f, "it names no `{SCHEMA_KEY}`"),
            Self::WrongSchema => write!(f, "it names another schema"),
            Self::MissingVersion => write!(f, "it has no integer `{SCHEMA_VERSION_KEY}`"),
            Self::UnknownVersion => {
                write!(f, "this Agent Harbor does not read that schema version")
            }
            Self::Invalid(problem) => write!(f, "it does not match its schema: {problem}"),
        }
    }
}

/// One refused copy of a world-data file: the structured form of its report
/// line ([`fmt::Display`]).
#[derive(Clone, Debug)]
pub struct WorldDataRefusal {
    /// The ah-lib path of the file (`world-data/providers/openai.toml`).
    pub asset: String,
    /// The tier the refused copy is in.
    pub tier: AssetTier,
    /// Where it is: a path, or `embedded ah-lib`.
    pub location: String,
    /// The schema the reader expected.
    pub expected_schema: &'static str,
    /// The schema the file names, when it names one.
    pub schema: Option<String>,
    /// The schema version the file names, when it names an integer one.
    pub schema_version: Option<i64>,
    /// The versions of `expected_schema` this build reads.
    pub supported_versions: &'static [u32],
    /// Why it was refused.
    pub reason: RefusalReason,
}

impl fmt::Display for WorldDataRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let schema = self.schema.as_deref().unwrap_or("(none)");
        let version = self
            .schema_version
            .map_or_else(|| "(none)".to_string(), |version| version.to_string());
        let supported: Vec<String> = self.supported_versions.iter().map(u32::to_string).collect();
        write!(
            f,
            "ah-lib://{} ({} copy, {}) refused: schema `{schema}` version {version}; \
             this Agent Harbor reads `{}` version {}; {}",
            self.asset,
            self.tier.label(),
            self.location,
            self.expected_schema,
            supported.join(", "),
            self.reason,
        )
    }
}

/// The outcome of reading one world-data file through the overlay chain.
#[derive(Clone, Debug)]
pub struct WorldDataLoad<T> {
    /// The ah-lib path read.
    pub asset: String,
    /// The copy in effect: the highest one not refused. `None` when every
    /// copy was refused or no tier has the file.
    pub loaded: Option<WorldDataFile<T>>,
    /// The copies refused, highest precedence first. Every one is above
    /// [`Self::loaded`], since the walk stops at the first accepted copy.
    pub refusals: Vec<WorldDataRefusal>,
}

impl<T> WorldDataLoad<T> {
    /// The data in effect, if any.
    pub fn data(&self) -> Option<&T> {
        self.loaded.as_ref().map(|file| &file.data)
    }

    /// No tier of the chain has the file at all (as opposed to every copy
    /// being refused).
    pub fn is_missing(&self) -> bool {
        self.loaded.is_none() && self.refusals.is_empty()
    }

    /// One report line per refused copy, each saying what is used instead:
    /// the accepted copy below it, or nothing.
    pub fn report_lines(&self) -> Vec<String> {
        let instead = match &self.loaded {
            Some(file) => format!(
                "the {} copy ({}) is used instead",
                file.tier.label(),
                file.location
            ),
            None => "no copy of it is used".to_string(),
        };
        self.refusals.iter().map(|refusal| format!("{refusal}; {instead}")).collect()
    }
}

/// Read the world-data file `asset` (an ah-lib path such as
/// `world-data/providers/openai.toml`) of kind `T` through `ah_lib`'s overlay
/// chain, refusing every copy that is unreadable, not TOML, of another schema,
/// of a version `T` does not read, or invalid for its version, and using the
/// first copy that is none of those (module documentation).
pub fn load_world_data<T: WorldDataKind>(ah_lib: &AhLib, asset: &str) -> WorldDataLoad<T> {
    let name = asset.rsplit('/').next().unwrap_or(asset).trim_end_matches(".toml").to_string();
    let mut refusals = Vec::new();
    for layer in world_data_layers(ah_lib, asset) {
        let location = layer.location();
        let mut refusal = WorldDataRefusal {
            asset: asset.to_string(),
            tier: layer.tier,
            location: location.clone(),
            expected_schema: T::SCHEMA,
            schema: None,
            schema_version: None,
            supported_versions: T::SUPPORTED_VERSIONS,
            reason: RefusalReason::MissingSchema,
        };
        match accept::<T>(layer.text, &name, &mut refusal) {
            Ok((schema_version, data)) => {
                return WorldDataLoad {
                    asset: asset.to_string(),
                    loaded: Some(WorldDataFile {
                        tier: layer.tier,
                        location,
                        schema_version,
                        data,
                    }),
                    refusals,
                };
            }
            Err(reason) => {
                refusal.reason = reason;
                refusals.push(refusal);
            }
        }
    }
    WorldDataLoad {
        asset: asset.to_string(),
        loaded: None,
        refusals,
    }
}

/// The copies of `asset` a world-data read walks, highest precedence first:
/// the overlay chain's ([`AhLib::load_path_layers`]), always ending at the
/// copy embedded in this binary. For other assets a configured base replaces
/// the embedded ones; world data falls back past it because the embedded copy
/// is the one file certain to carry a schema version this build reads, so an
/// ah-lib updated to a newer version than this build knows still leaves the
/// release's own data in effect (`specs/ah-lib/ah-lib-overview.md` § 5).
fn world_data_layers(ah_lib: &AhLib, asset: &str) -> Vec<ah_lib_loader::AssetLayer> {
    let mut layers = ah_lib.load_path_layers(asset);
    if !layers.iter().any(|layer| layer.tier == AssetTier::Embedded) {
        layers.extend(AhLib::embedded_layer(asset));
    }
    layers
}

/// Check one copy, recording its schema and version in `refusal` as they are
/// found so a refusal for a later reason still names them.
fn accept<T: WorldDataKind>(
    text: Result<String, ah_lib_loader::AhLibError>,
    name: &str,
    refusal: &mut WorldDataRefusal,
) -> Result<(u32, T), RefusalReason> {
    let text = text.map_err(|error| RefusalReason::Unreadable(error.to_string()))?;
    let document: toml::Table =
        toml::from_str(&text).map_err(|error| RefusalReason::NotToml(one_line(error.message())))?;
    let schema = document.get(SCHEMA_KEY);
    let version = document.get(SCHEMA_VERSION_KEY);
    refusal.schema = schema.and_then(toml::Value::as_str).map(str::to_string);
    refusal.schema_version = version.and_then(toml::Value::as_integer);
    match refusal.schema.as_deref() {
        None => return Err(RefusalReason::MissingSchema),
        Some(schema) if schema != T::SCHEMA => return Err(RefusalReason::WrongSchema),
        Some(_) => {}
    }
    let version = refusal.schema_version.ok_or(RefusalReason::MissingVersion)?;
    let version = u32::try_from(version)
        .ok()
        .filter(|version| T::SUPPORTED_VERSIONS.contains(version))
        .ok_or(RefusalReason::UnknownVersion)?;
    let data = T::from_text(version, name, &text)
        .map_err(|problem| RefusalReason::Invalid(one_line(&problem)))?;
    Ok((version, data))
}

/// `text` on one line, so a multi-line parser message fits a report line.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
