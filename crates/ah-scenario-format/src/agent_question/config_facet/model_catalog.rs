// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words daybreak luna astra terra hydrogen argon xhigh

//! The configuration facet's **built-in model catalogs**: per
//! `(agent, version-scope)`, the model provider the agent's code fixes and the
//! models its built-in catalog offers (`specs/Agent-Capability-Model.md`
//! § Configuration Facet). These are facts of the agent's own code, so they
//! are static records; which model fills each model tier, and the providers'
//! current models and prices, are world data in ah-lib (AHLIB-AREQ1), and the
//! tier resolver of the Shared Agent Configuration
//! (`ah_agents::agent_config::model_tiers`) limits the world data's tier
//! models to the ones a record here offers
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
//! reasoning effort).
//!
//! A record is found like every facet record ([`resolve_version_scoped`]): an
//! exact version wins, else the newest `From` change point at or below the
//! version, else an `Any` record. An unknown version (the launch's probe
//! failed) reads only `Any` records, so an agent whose catalog changes between
//! versions (Codex, Antigravity CLI) has no catalog when its version is not
//! known.
//!
//! The records and their sources:
//!
//! - **Codex CLI**: the catalog compiled into the binary
//!   (`codex-rs/models-manager/models.json`, `bundled_models_response`). One
//!   record per release range whose catalog differs, read from the release
//!   tags of `third-party/codex` (`rust-v0.144.0` … `rust-v0.175.0`, every
//!   non-pre-release tag) on 2026-12-09; the installed Nix package
//!   `codex-0.167.1` (`libexec/codex/bin/codex`) carries the same catalog as
//!   its tag. Each model's effort levels are its `supported_reasoning_levels`
//!   (the effort clamp of `session_settings::model_effort_levels` reads them
//!   here). A running Codex replaces the bundled catalog with the server's
//!   `/models` answer for the signed-in account, cached in
//!   `$CODEX_HOME/models_cache.json` (`codex-rs/models-manager/src/manager.rs`,
//!   `MODEL_CACHE_FILE`, a 300-second TTL), so the models one host's Codex
//!   lists can differ from these records for the same version; the records
//!   are what the version itself ships.
//! - **Antigravity CLI** (`agy`): the built-in model list of the binary
//!   (`defaultmodels.*`), read from the installed Nix packages
//!   `google-antigravity-cli-1.5.5` and `-1.5.18` on 2026-12-09: each
//!   picker entry is one id per thinking level (`gemini-4-hydrogen-low`)
//!   with its display name (`Gemini 4 Hydrogen (Low)`), which `agy --model`
//!   takes (`specs/3rd-Party-Agents/AntiGravity.md`), recorded as the id's
//!   alias. Only entries whose id and display name both appear in the binary
//!   are recorded.
//! - **Claude Code**: the aliases of its documentation for every version
//!   (`haiku`, `sonnet`, `opus`), and the baked-in catalog of the installed
//!   2.1.322 (`aliases`, `latest_per_family`, `best = "opus"`).
//! - **Gemini CLI**: `VALID_GEMINI_MODELS` and the aliases of
//!   `@google/gemini-cli-core` `dist/src/config/models.js`, identical in the
//!   installed 0.66.0 and 0.68.0.
//! - **OpenCode**: no catalog of its own limits it. Its model is
//!   `<provider>/<model>`, the provider is the user's choice and the model ids
//!   are that provider's (OpenCode's models.dev catalog, refreshed at run
//!   time), so it is recorded as offering every model of its configured
//!   provider.
//!
//! An agent with no record here has no known catalog, and a tier is a
//! `partial` loss for it.

use ah_domain_types::AgentSoftware;

use super::Basis;
use crate::agent_question::capabilities::{VersionScope, resolve_version_scoped};

/// Where an agent's model provider comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProvider {
    /// The agent's code fixes it: a provider of the world data's provider
    /// catalogs (`openai`, `anthropic`, `google`).
    Fixed(&'static str),
    /// The prefix of the configured model `<provider>/<model>` (OpenCode).
    /// The agent's own spelling of a model is then `<provider>/<id>`.
    ConfiguredModelPrefix,
}

/// What an agent version's built-in catalog offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogOffer {
    /// These models, and nothing else.
    Listed(&'static [CatalogModel]),
    /// Any model id of its provider: the agent passes the id through
    /// (OpenCode).
    AnyProviderModel,
}

/// One model of a built-in catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogModel {
    /// The id the agent selects the model by (Codex's `slug`, agy's model
    /// id, Claude Code's model id).
    pub id: &'static str,
    /// Other names the agent selects the same model by (Claude Code's
    /// `haiku`, agy's display name).
    pub aliases: &'static [&'static str],
    /// The effort levels the model advertises, in the agent's own names,
    /// where the catalog records them (Codex's `supported_reasoning_levels`).
    pub effort_levels: Option<&'static [&'static str]>,
}

impl CatalogModel {
    /// Whether `name` is this model's id or one of its aliases.
    pub fn is_named(&self, name: &str) -> bool {
        self.id == name || self.aliases.contains(&name)
    }
}

/// One agent version range's built-in model catalog.
#[derive(Clone, Debug)]
pub struct ModelCatalog {
    /// The agent.
    pub agent: AgentSoftware,
    /// The versions whose catalog this is.
    pub versions: VersionScope,
    /// Its model provider.
    pub provider: ModelProvider,
    /// What it offers.
    pub offer: CatalogOffer,
    /// What the record rests on.
    pub basis: Basis,
}

impl ModelCatalog {
    /// Whether the catalog offers a model named `name` (its id or an alias).
    /// A catalog that offers every model of its provider offers any name.
    pub fn offers(&self, name: &str) -> bool {
        match self.offer {
            CatalogOffer::Listed(models) => models.iter().any(|model| model.is_named(name)),
            CatalogOffer::AnyProviderModel => true,
        }
    }

    /// The listed model named `name` (id or alias), if the catalog lists it.
    pub fn model(&self, name: &str) -> Option<&'static CatalogModel> {
        match self.offer {
            CatalogOffer::Listed(models) => models.iter().find(|model| model.is_named(name)),
            CatalogOffer::AnyProviderModel => None,
        }
    }

    /// The listed models; empty for a catalog that offers every model of its
    /// provider.
    pub fn listed(&self) -> &'static [CatalogModel] {
        match self.offer {
            CatalogOffer::Listed(models) => models,
            CatalogOffer::AnyProviderModel => &[],
        }
    }
}

const TO_XHIGH: &[&str] = &["low", "medium", "high", "xhigh"];
const TO_MAX: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const TO_ULTRA: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultra"];

/// A Codex catalog model: an id (`slug`) and its reasoning levels.
const fn codex(id: &'static str, levels: &'static [&'static str]) -> CatalogModel {
    CatalogModel {
        id,
        aliases: &[],
        effort_levels: Some(levels),
    }
}

/// A model with no effort levels recorded.
const fn named(id: &'static str, aliases: &'static [&'static str]) -> CatalogModel {
    CatalogModel {
        id,
        aliases,
        effort_levels: None,
    }
}

/// The Codex catalog of the releases from `first` on, read at `source` (the
/// release tags that carry the same `models.json` models and levels).
const fn codex_catalog(
    first: &'static str,
    source: &'static str,
    models: &'static [CatalogModel],
) -> ModelCatalog {
    ModelCatalog {
        agent: AgentSoftware::Codex,
        versions: VersionScope::From(first),
        provider: ModelProvider::Fixed("openai"),
        offer: CatalogOffer::Listed(models),
        basis: Basis::Documented {
            source,
            date: "2026-12-09",
        },
    }
}

// Each list is one release range's `models.json`, in its `priority` order.

const CODEX_0_144_0: &[CatalogModel] = &[
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-5.5", TO_XHIGH),
    codex("gpt-5.4", TO_XHIGH),
    codex("gpt-5.4-mini", TO_XHIGH),
    codex("gpt-5.2", TO_XHIGH),
    codex("codex-auto-review", TO_XHIGH),
];

const CODEX_0_150_0: &[CatalogModel] = &[
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("gpt-5.4", TO_XHIGH),
    codex("gpt-5.4-mini", TO_XHIGH),
    codex("gpt-5.2", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

const CODEX_0_153_1: &[CatalogModel] = &[
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("gpt-5.4", TO_XHIGH),
    codex("gpt-5.4-mini", TO_XHIGH),
    codex("gpt-5.2", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

const CODEX_0_155_0: &[CatalogModel] = &[
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("gpt-5.4", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

const CODEX_0_156_1: &[CatalogModel] = &[
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-6-sol", TO_ULTRA),
    codex("gpt-6-luna", TO_MAX),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("gpt-5.4", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

const CODEX_0_158_0: &[CatalogModel] = &[
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-6-sol", TO_ULTRA),
    codex("gpt-6-luna", TO_MAX),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

const CODEX_0_159_1: &[CatalogModel] = &[
    codex("gpt-6.1-sol", TO_ULTRA),
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-6-sol", TO_ULTRA),
    codex("gpt-6-luna", TO_MAX),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

/// The catalog of the installed Codex 0.167.1 (and of 0.165.0 … 0.169.0).
const CODEX_0_165_0: &[CatalogModel] = &[
    codex("gpt-6.1-sol", TO_ULTRA),
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-6-sol", TO_ULTRA),
    codex("gpt-6-luna", TO_MAX),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-6.1-terra", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

const CODEX_0_169_1: &[CatalogModel] = &[
    codex("gpt-6.2-sol", TO_ULTRA),
    codex("gpt-6.2-astra", TO_ULTRA),
    codex("gpt-6.1-terra", TO_ULTRA),
    codex("gpt-6.1-sol", TO_ULTRA),
    codex("gpt-6-astra", TO_ULTRA),
    codex("gpt-6-sol", TO_ULTRA),
    codex("gpt-6-luna", TO_MAX),
    codex("gpt-5.6-sol", TO_ULTRA),
    codex("gpt-5.6-terra", TO_ULTRA),
    codex("gpt-5.6-luna", TO_MAX),
    codex("gpt-daybreak-blue-latest", TO_ULTRA),
    codex("gpt-daybreak-red-latest", TO_ULTRA),
    codex("gpt-5.5", TO_XHIGH),
    codex("codex-auto-review", TO_MAX),
];

/// Antigravity CLI 1.5.5's picker entries (no Gemini 4 Hydrogen, no Gemini 4
/// Neon).
const AGY_1_5_5: &[CatalogModel] = &[
    named("gemini-4-carbon-low", &["Gemini 4 Carbon (Low)"]),
    named("gemini-4-carbon-medium", &["Gemini 4 Carbon (Medium)"]),
    named("gemini-4-carbon-high", &["Gemini 4 Carbon (High)"]),
    named("gemini-4-argon-low", &["Gemini 4 Argon (Low)"]),
    named("gemini-4-argon-medium", &["Gemini 4 Argon (Medium)"]),
    named("gemini-4-argon-high", &["Gemini 4 Argon (High)"]),
    named("gemini-3.8-flash-low", &["Gemini 3.8 Flash (Low)"]),
    named("gemini-3.8-flash-medium", &["Gemini 3.8 Flash (Medium)"]),
    named("gemini-3.8-flash-high", &["Gemini 3.8 Flash (High)"]),
    named("gemini-3.7-flash-low", &["Gemini 3.7 Flash (Low)"]),
    named("gemini-3.7-flash-medium", &["Gemini 3.7 Flash (Medium)"]),
    named("gemini-3.7-flash-high", &["Gemini 3.7 Flash (High)"]),
    named("gemini-3.6-flash-low", &["Gemini 3.6 Flash (Low)"]),
    named("gemini-3.6-flash-medium", &["Gemini 3.6 Flash (Medium)"]),
    named("gemini-3.6-flash-high", &["Gemini 3.6 Flash (High)"]),
    named("gemini-3.5-flash-low", &["Gemini 3.5 Flash (Low)"]),
    named("gemini-3.1-pro-low", &["Gemini 3.1 Pro (Low)"]),
    named("gemini-3.1-pro-high", &["Gemini 3.1 Pro (High)"]),
    named("claude-opus-5-5-low", &["Claude Opus 5.5 (Low)"]),
    named("claude-opus-5-5-medium", &["Claude Opus 5.5 (Medium)"]),
    named("claude-opus-5-5-high", &["Claude Opus 5.5 (High)"]),
    named("claude-opus-5-5-max", &["Claude Opus 5.5 (Max)"]),
    named("claude-sonnet-5-5-low", &["Claude Sonnet 5.5 (Low)"]),
    named("claude-sonnet-5-5-medium", &["Claude Sonnet 5.5 (Medium)"]),
    named("claude-sonnet-5-5-high", &["Claude Sonnet 5.5 (High)"]),
    named("claude-sonnet-5-5-max", &["Claude Sonnet 5.5 (Max)"]),
];

/// Antigravity CLI 1.5.18's picker entries: 1.5.5's, plus Gemini 4 Hydrogen
/// and Gemini 4 Neon (each to `xhigh`).
const AGY_1_5_18: &[CatalogModel] = &[
    named("gemini-4-hydrogen-low", &["Gemini 4 Hydrogen (Low)"]),
    named("gemini-4-hydrogen-medium", &["Gemini 4 Hydrogen (Medium)"]),
    named("gemini-4-hydrogen-high", &["Gemini 4 Hydrogen (High)"]),
    named("gemini-4-hydrogen-xhigh", &["Gemini 4 Hydrogen (XHigh)"]),
    named("gemini-4-neon-low", &["Gemini 4 Neon (Low)"]),
    named("gemini-4-neon-medium", &["Gemini 4 Neon (Medium)"]),
    named("gemini-4-neon-high", &["Gemini 4 Neon (High)"]),
    named("gemini-4-neon-xhigh", &["Gemini 4 Neon (XHigh)"]),
    named("gemini-4-carbon-low", &["Gemini 4 Carbon (Low)"]),
    named("gemini-4-carbon-medium", &["Gemini 4 Carbon (Medium)"]),
    named("gemini-4-carbon-high", &["Gemini 4 Carbon (High)"]),
    named("gemini-4-argon-low", &["Gemini 4 Argon (Low)"]),
    named("gemini-4-argon-medium", &["Gemini 4 Argon (Medium)"]),
    named("gemini-4-argon-high", &["Gemini 4 Argon (High)"]),
    named("gemini-3.8-flash-low", &["Gemini 3.8 Flash (Low)"]),
    named("gemini-3.8-flash-medium", &["Gemini 3.8 Flash (Medium)"]),
    named("gemini-3.8-flash-high", &["Gemini 3.8 Flash (High)"]),
    named("gemini-3.7-flash-low", &["Gemini 3.7 Flash (Low)"]),
    named("gemini-3.7-flash-medium", &["Gemini 3.7 Flash (Medium)"]),
    named("gemini-3.7-flash-high", &["Gemini 3.7 Flash (High)"]),
    named("gemini-3.6-flash-low", &["Gemini 3.6 Flash (Low)"]),
    named("gemini-3.6-flash-medium", &["Gemini 3.6 Flash (Medium)"]),
    named("gemini-3.6-flash-high", &["Gemini 3.6 Flash (High)"]),
    named("gemini-3.5-flash-low", &["Gemini 3.5 Flash (Low)"]),
    named("gemini-3.1-pro-low", &["Gemini 3.1 Pro (Low)"]),
    named("gemini-3.1-pro-high", &["Gemini 3.1 Pro (High)"]),
    named("claude-opus-5-5-low", &["Claude Opus 5.5 (Low)"]),
    named("claude-opus-5-5-medium", &["Claude Opus 5.5 (Medium)"]),
    named("claude-opus-5-5-high", &["Claude Opus 5.5 (High)"]),
    named("claude-opus-5-5-max", &["Claude Opus 5.5 (Max)"]),
    named("claude-sonnet-5-5-low", &["Claude Sonnet 5.5 (Low)"]),
    named("claude-sonnet-5-5-medium", &["Claude Sonnet 5.5 (Medium)"]),
    named("claude-sonnet-5-5-high", &["Claude Sonnet 5.5 (High)"]),
    named("claude-sonnet-5-5-max", &["Claude Sonnet 5.5 (Max)"]),
];

/// The aliases every Claude Code version documents.
const CLAUDE_DOCUMENTED: &[CatalogModel] = &[
    named("haiku", &[]),
    named("sonnet", &[]),
    named("opus", &[]),
];

/// Claude Code 2.1.322's baked-in catalog: each model's id and the aliases
/// that select it (`best` selects Opus).
const CLAUDE_2_1_322: &[CatalogModel] = &[
    named("claude-haiku-5-5", &["haiku"]),
    named("claude-sonnet-5-5", &["sonnet"]),
    named("claude-opus-5-5", &["opus", "best"]),
    named("claude-fable-5-2", &["fable"]),
];

/// Gemini CLI's `VALID_GEMINI_MODELS` and its aliases (`auto`, `pro`,
/// `flash`, `flash-lite`), which the CLI maps to a model itself.
const GEMINI_0_66_0: &[CatalogModel] = &[
    named("gemini-3-pro-preview", &[]),
    named("gemini-3.1-pro-preview", &[]),
    named("gemini-3.1-pro-preview-customtools", &[]),
    named("gemini-3-flash-preview", &[]),
    named("gemini-2.5-pro", &[]),
    named("gemini-3.5-flash", &[]),
    named("gemini-3-flash", &[]),
    named("gemini-3.1-flash-lite", &[]),
    named("gemini-3.8-flash", &[]),
    named("gemini-3.5-flash-lite", &[]),
    named("gemma-4-31b-it", &[]),
    named("gemma-4-26b-a4b-it", &[]),
    named("auto", &[]),
    named("pro", &[]),
    named("flash", &[]),
    named("flash-lite", &[]),
];

/// Every recorded built-in model catalog.
pub const MODEL_CATALOGS: &[ModelCatalog] = &[
    codex_catalog(
        "0.144.0",
        "third-party/codex rust-v0.144.0..rust-v0.149.1 codex-rs/models-manager/models.json",
        CODEX_0_144_0,
    ),
    codex_catalog(
        "0.150.0",
        "third-party/codex rust-v0.150.0..rust-v0.153.0 codex-rs/models-manager/models.json",
        CODEX_0_150_0,
    ),
    codex_catalog(
        "0.153.1",
        "third-party/codex rust-v0.153.1..rust-v0.154.0 codex-rs/models-manager/models.json",
        CODEX_0_153_1,
    ),
    codex_catalog(
        "0.155.0",
        "third-party/codex rust-v0.155.0..rust-v0.156.0 codex-rs/models-manager/models.json",
        CODEX_0_155_0,
    ),
    codex_catalog(
        "0.156.1",
        "third-party/codex rust-v0.156.1..rust-v0.157.1 codex-rs/models-manager/models.json",
        CODEX_0_156_1,
    ),
    codex_catalog(
        "0.158.0",
        "third-party/codex rust-v0.158.0..rust-v0.159.0 codex-rs/models-manager/models.json",
        CODEX_0_158_0,
    ),
    codex_catalog(
        "0.159.1",
        "third-party/codex rust-v0.159.1..rust-v0.164.0 codex-rs/models-manager/models.json",
        CODEX_0_159_1,
    ),
    codex_catalog(
        "0.165.0",
        "third-party/codex rust-v0.165.0..rust-v0.169.0 codex-rs/models-manager/models.json; \
         the installed Nix package codex-0.167.1 (libexec/codex/bin/codex) compiles the same catalog",
        CODEX_0_165_0,
    ),
    codex_catalog(
        "0.169.1",
        "third-party/codex rust-v0.169.1..rust-v0.175.0 codex-rs/models-manager/models.json",
        CODEX_0_169_1,
    ),
    ModelCatalog {
        agent: AgentSoftware::AntiGravity,
        versions: VersionScope::From("1.5.5"),
        provider: ModelProvider::Fixed("google"),
        offer: CatalogOffer::Listed(AGY_1_5_5),
        basis: Basis::Documented {
            source: "the built-in model list of the installed Nix package \
                     google-antigravity-cli-1.5.5-6740358537805824 (bin/agy)",
            date: "2026-12-09",
        },
    },
    ModelCatalog {
        agent: AgentSoftware::AntiGravity,
        versions: VersionScope::From("1.5.18"),
        provider: ModelProvider::Fixed("google"),
        offer: CatalogOffer::Listed(AGY_1_5_18),
        basis: Basis::Documented {
            source: "the built-in model list of the installed Nix package \
                     google-antigravity-cli-1.5.18-6386224290725888 (bin/agy, \
                     defaultmodels.Gemini4Hydrogen); agy 1.5.18 ran gemini-4-hydrogen-low \
                     as its fast model (voice-mgr, 2026-12-08)",
            date: "2026-12-09",
        },
    },
    ModelCatalog {
        agent: AgentSoftware::Claude,
        versions: VersionScope::Any,
        provider: ModelProvider::Fixed("anthropic"),
        offer: CatalogOffer::Listed(CLAUDE_DOCUMENTED),
        basis: Basis::Documented {
            source: "Claude Code documentation, Model configuration → Model aliases \
                     (https://code.claude.com/docs/en/model-config)",
            date: "2026-12-09",
        },
    },
    ModelCatalog {
        agent: AgentSoftware::Claude,
        versions: VersionScope::From("2.1.322"),
        provider: ModelProvider::Fixed("anthropic"),
        offer: CatalogOffer::Listed(CLAUDE_2_1_322),
        basis: Basis::Documented {
            source: "the baked-in model catalog of the installed Nix package \
                     claude-code-2.1.322 (bin/.claude-wrapped: aliases, latest_per_family, \
                     best = \"opus\")",
            date: "2026-12-09",
        },
    },
    ModelCatalog {
        agent: AgentSoftware::Gemini,
        versions: VersionScope::From("0.66.0"),
        provider: ModelProvider::Fixed("google"),
        offer: CatalogOffer::Listed(GEMINI_0_66_0),
        basis: Basis::Documented {
            source: "@google/gemini-cli-core dist/src/config/models.js (VALID_GEMINI_MODELS, \
                     GEMINI_MODEL_ALIAS_*) of the installed Nix packages gemini-cli-0.66.0 \
                     and gemini-cli-0.68.0",
            date: "2026-12-09",
        },
    },
    ModelCatalog {
        agent: AgentSoftware::Opencode,
        versions: VersionScope::Any,
        provider: ModelProvider::ConfiguredModelPrefix,
        offer: CatalogOffer::AnyProviderModel,
        basis: Basis::Documented {
            source: "specs/Shared-Agent-Configuration/Session-Settings.md § Model and reasoning \
                     effort (OpenCode's model is `<provider>/<model>`, its provider the user's \
                     choice)",
            date: "2026-12-09",
        },
    },
];

/// The built-in model catalog of `agent` at `version` (as the agent prints
/// it; see [`super::normalize_agent_version`]), from [`MODEL_CATALOGS`].
pub fn model_catalog(agent: AgentSoftware, version: Option<&str>) -> Option<&'static ModelCatalog> {
    model_catalog_in(MODEL_CATALOGS, agent, version)
}

/// [`model_catalog`] over another record table (a test's).
pub fn model_catalog_in<'a>(
    catalogs: &'a [ModelCatalog],
    agent: AgentSoftware,
    version: Option<&str>,
) -> Option<&'a ModelCatalog> {
    let normalized = version.and_then(super::normalize_agent_version);
    let entries = catalogs.iter().filter(move |catalog| catalog.agent == agent);
    resolve_version_scoped(entries, normalized, |catalog| &catalog.versions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_question::capabilities::version_at_or_above;

    /// Each agent has at most one record per version scope, the Codex
    /// records' change points ascend, and no catalog lists a name twice.
    #[test]
    fn records_are_unique_and_names_are_distinct() {
        for (index, catalog) in MODEL_CATALOGS.iter().enumerate() {
            for other in &MODEL_CATALOGS[index + 1..] {
                assert!(
                    !(catalog.agent == other.agent
                        && format!("{:?}", catalog.versions) == format!("{:?}", other.versions)),
                    "duplicate record {catalog:?}"
                );
            }
            let mut names: Vec<&str> = catalog
                .listed()
                .iter()
                .flat_map(|model| std::iter::once(model.id).chain(model.aliases.iter().copied()))
                .collect();
            let count = names.len();
            names.sort_unstable();
            names.dedup();
            assert_eq!(
                names.len(),
                count,
                "{:?} {:?}",
                catalog.agent,
                catalog.versions
            );
        }
        let anchors: Vec<&str> = MODEL_CATALOGS
            .iter()
            .filter(|catalog| catalog.agent == AgentSoftware::Codex)
            .filter_map(|catalog| match catalog.versions {
                VersionScope::From(anchor) => Some(anchor),
                _ => None,
            })
            .collect();
        for pair in anchors.windows(2) {
            assert!(
                !version_at_or_above(pair[0], pair[1]),
                "change points out of order: {pair:?}"
            );
        }
    }

    /// A version resolves to its range's catalog; an unknown version reads
    /// only the `Any` records.
    #[test]
    fn catalogs_resolve_per_version() {
        let codex = |version| model_catalog(AgentSoftware::Codex, Some(version));
        let installed = codex("codex-cli 0.167.1").expect("0.167.1 is recorded");
        assert!(installed.offers("gpt-6-luna") && installed.offers("gpt-6.1-terra"));
        assert!(!installed.offers("gpt-6.2-sol"));
        let older = codex("0.150.0").expect("0.150.0 is recorded");
        assert!(!older.offers("gpt-6-luna") && older.offers("gpt-5.6-luna"));
        assert!(codex("0.169.1").expect("recorded").offers("gpt-6.2-sol"));
        assert!(codex("0.143.0").is_none());
        assert!(model_catalog(AgentSoftware::Codex, None).is_none());

        let agy = |version| model_catalog(AgentSoftware::AntiGravity, Some(version));
        assert!(agy("1.5.18").expect("recorded").offers("gemini-4-hydrogen-low"));
        assert!(agy("1.5.18").expect("recorded").offers("Gemini 4 Hydrogen (Low)"));
        assert!(!agy("1.5.5").expect("recorded").offers("gemini-4-hydrogen-low"));

        let claude = model_catalog(AgentSoftware::Claude, None).expect("the documented aliases");
        assert!(claude.offers("haiku") && !claude.offers("claude-haiku-5-5"));
        let claude =
            model_catalog(AgentSoftware::Claude, Some("2.1.322 (Claude Code)")).expect("recorded");
        assert!(claude.offers("haiku") && claude.offers("claude-haiku-5-5"));

        let opencode = model_catalog(AgentSoftware::Opencode, None).expect("recorded");
        assert_eq!(opencode.provider, ModelProvider::ConfiguredModelPrefix);
        assert!(opencode.offers("anything"));
        assert!(model_catalog(AgentSoftware::Grok, Some("1.0.77")).is_none());
    }
}
