// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words luna

//! Model tiers: what a command's or a subagent's `model` means in one agent
//! version (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model
//! and reasoning effort; `Subagents.md` § Never wider; `Commands.md`
//! § Template language, "Model and subagent").
//!
//! One resolver for both emitters ([`ModelTiers`]): `inherit` (or absent)
//! names no model; anything that is not a tier is an exact model, passed
//! through; a tier (`fast`, `balanced`, `strongest`) resolves in three steps:
//!
//! 1. `agent-config.model-tiers.<tier>.<agent>` (any configuration name of
//!    the agent, `Agent-Specific.md` § Agent names), when a configured layer
//!    sets it: the operator's override,
//!    used as written;
//! 2. otherwise the tier's models in the world data's provider model catalog
//!    for the agent's provider (`ah-lib://world-data/providers/<provider>.toml`,
//!    read through the ah-lib overlay chain the launch selected), in their
//!    order of preference, limited to the models the agent version's
//!    built-in catalog offers (the capability model's static record,
//!    `config_facet::model_catalog`): the first tier model the catalog
//!    offers under its world-data name, its id or one of its aliases, in
//!    that order, is used, spelled as the catalog spells it (an agent that
//!    takes any model of its provider, OpenCode, gets `<provider>/<id>`);
//! 3. otherwise the tier is a `partial` loss with the reason, and the item
//!    runs on the session's model.
//!
//! The agent's provider is the one its catalog record names, or, for
//! OpenCode, the prefix of the launch's model (`--model`, a
//! `default-agents` entry's `model`), else of `agents.opencode.model`. The
//! version is the one the launch probed ([`TargetAgent::version`]); an
//! unknown version reads only the records that hold for every version, so
//! an agent whose catalog changes between versions has no catalog then, and
//! the tier is `partial`.
//!
//! A world-data model whose catalog lists one id per thinking level
//! (Antigravity CLI's `gemini-4-hydrogen-low` … `-xhigh`, aliases of
//! `gemini-4-hydrogen` in the world data) resolves to the first of those the
//! world data lists that the agent offers, so the world data decides the
//! level a tier carries. `agent-config.effort` does not choose the variant:
//! it is delivered through its own native form, unchanged.
//!
//! The emitters record which delivered item used which tier, and how
//! ([`LaunchReport::use_model_tier`]); [`report_model_tiers`] then gives,
//! after every emitter ran, every configured `model-tiers` value one line
//! (naming it as the override of the world data when an item used it), every
//! world-data tier model an item used one line with the catalog copy and the
//! tier's `as-of` date, and every refused world-data copy the resolver read
//! one line ([`ModelTiers::record_refusals`]). A world-data tier no item used
//! is not reported.
//!
//! The capability-model upkeep's tier-coverage check ([`tier_coverage`] for
//! one agent version, [`recorded_tier_coverage`] over every recorded
//! catalog; `specs/Agent-Capability-Model.md` § Configuration Facet, "The
//! upkeep check") reports a version whose built-in catalog offers none of a
//! tier's world-data models. It matches through the resolver's own
//! [`first_offered_tier_model`], so the check and the resolver cannot
//! disagree about what a version offers.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use ah_config_types::agent_config::agents::config_agent_name;
use ah_config_types::agent_config::{AgentConfigResolution, LayerRef};
use ah_domain_types::AgentSoftware;
use ah_lib_loader::AhLib;
use ah_scenario_format::agent_question::capabilities::VersionScope;
use ah_scenario_format::agent_question::config_facet::model_catalog::{
    CatalogOffer, MODEL_CATALOGS, ModelCatalog, ModelProvider, model_catalog,
};
use ah_world_data::{
    ModelTier, ProviderCatalog, TierModels, load_provider_catalog, provider_catalog_asset,
};

use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{LaunchFacts, TargetAgent, applies_to};

/// Where a tier's model came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TierOrigin {
    /// `agent-config.model-tiers.<tier>.<agent>`, set by `layer` under the
    /// configuration spelling `agent`.
    Configured {
        /// The spelling of the agent the value is keyed by.
        agent: String,
        /// The layer that set it.
        layer: LayerRef,
    },
    /// The world data's provider model catalog.
    WorldData(WorldDataTier),
}

/// One world-data tier model as a launch used it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorldDataTier {
    /// The provider (`openai`).
    pub provider: String,
    /// The ah-lib path of its catalog (`world-data/providers/openai.toml`).
    pub asset: String,
    /// Which copy of the overlay chain was read (`embedded copy, embedded
    /// ah-lib`).
    pub copy: String,
    /// The tier model as the world data names it (`gemini-4-hydrogen`).
    pub entry: String,
    /// The tier assignment's `as-of` date.
    pub as_of: String,
}

/// A tier resolved to a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierUse {
    /// The tier.
    pub tier: ModelTier,
    /// The model the agent is given, in the agent's own spelling.
    pub model: String,
    /// Where it came from.
    pub origin: TierOrigin,
}

/// What a `model` means in one agent version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelChoice {
    /// No model field: the session's model.
    Inherit,
    /// This model, named exactly (`tier` is `None`) or through a tier.
    Model {
        /// The model the agent is given.
        model: String,
        /// The tier it was resolved from, if any.
        tier: Option<TierUse>,
    },
    /// A tier that resolves to no model for the agent version: the session's
    /// model, with a loss naming `reason`.
    UnresolvedTier {
        /// The tier.
        tier: ModelTier,
        /// Why it has no model.
        reason: String,
    },
}

/// The model-tier resolver of one launch (module documentation). It reads
/// the world data at most once per tier, so every item of an emitter that
/// names one tier gets the same model.
pub struct ModelTiers<'a> {
    resolution: &'a AgentConfigResolution,
    agent: AgentSoftware,
    version: Option<String>,
    catalog: Option<&'static ModelCatalog>,
    session_model: Option<String>,
    world: AhLib,
    resolved: RefCell<BTreeMap<ModelTier, Result<TierUse, String>>>,
    refusals: RefCell<BTreeSet<(String, String)>>,
}

impl<'a> ModelTiers<'a> {
    /// The resolver for `target` under `resolution`, reading world data
    /// through the ah-lib chain `launch` names ([`LaunchFacts::world_data`],
    /// else the copy embedded in this release) and taking OpenCode's
    /// provider from the launch's model, else from `agents.<agent>.model`.
    pub fn new(
        resolution: &'a AgentConfigResolution,
        target: &TargetAgent,
        launch: &LaunchFacts,
    ) -> Self {
        let session_model = launch
            .model
            .clone()
            .or_else(|| configured_agent_model(resolution, target.agent));
        Self {
            resolution,
            agent: target.agent,
            version: target.version.clone(),
            catalog: model_catalog(target.agent, target.version.as_deref()),
            session_model,
            world: launch.world_data.clone().unwrap_or_else(AhLib::embedded),
            resolved: RefCell::new(BTreeMap::new()),
            refusals: RefCell::new(BTreeSet::new()),
        }
    }

    /// Resolve `model`: `inherit` or absent, a tier (module documentation),
    /// or an exact model.
    pub fn resolve(&self, model: Option<&str>) -> ModelChoice {
        match model {
            None | Some("inherit") => ModelChoice::Inherit,
            Some(name) => match ModelTier::parse(name) {
                Some(tier) => match self.resolve_tier(tier) {
                    Ok(used) => ModelChoice::Model {
                        model: used.model.clone(),
                        tier: Some(used),
                    },
                    Err(reason) => ModelChoice::UnresolvedTier { tier, reason },
                },
                None => ModelChoice::Model {
                    model: name.to_string(),
                    tier: None,
                },
            },
        }
    }

    /// The model `tier` resolves to for this agent version, or why it has
    /// none.
    pub fn resolve_tier(&self, tier: ModelTier) -> Result<TierUse, String> {
        if let Some(done) = self.resolved.borrow().get(&tier) {
            return done.clone();
        }
        let outcome = self.configured(tier).map_or_else(|| self.world_data_tier(tier), Ok);
        self.resolved.borrow_mut().insert(tier, outcome.clone());
        outcome
    }

    /// Give every world-data copy the resolver refused one report line.
    pub fn record_refusals(&self, report: &mut LaunchReport) {
        for (asset, line) in self.refusals.borrow().iter() {
            report.note_world_data_refusal(asset, line);
        }
    }

    /// Step 1: the operator's `model-tiers` value for the agent.
    fn configured(&self, tier: ModelTier) -> Option<TierUse> {
        let per_agent = self.resolution.model_tiers.get(tier.as_str())?;
        let (spelling, value) = per_agent
            .iter()
            .find(|(spelling, _)| applies_to(Some(std::slice::from_ref(*spelling)), self.agent))?;
        Some(TierUse {
            tier,
            model: value.value.clone(),
            origin: TierOrigin::Configured {
                agent: spelling.clone(),
                layer: value.layer.clone(),
            },
        })
    }

    /// The agent version as a report names it.
    fn agent_label(&self) -> String {
        let agent = config_agent_name(self.agent);
        match self.version.as_deref() {
            Some(version) => format!("{agent} {version}"),
            None => format!("{agent} (version unknown)"),
        }
    }

    /// Step 2: the world data's tier models, limited to the catalog.
    fn world_data_tier(&self, tier: ModelTier) -> Result<TierUse, String> {
        let catalog = self.catalog.ok_or_else(|| {
            format!(
                "the capability model records no built-in model catalog for {}",
                self.agent_label()
            )
        })?;
        let provider = catalog_provider(catalog, self.session_model.as_deref())?;
        let asset = provider_catalog_asset(&provider)
            .ok_or_else(|| format!("the provider `{provider}` is not a world-data catalog name"))?;
        let load =
            ah_world_data::load_world_data::<ah_world_data::ProviderCatalog>(&self.world, &asset);
        {
            let mut refusals = self.refusals.borrow_mut();
            for line in load.report_lines() {
                refusals.insert((asset.clone(), line));
            }
        }
        let Some(file) = &load.loaded else {
            return Err(if load.is_missing() {
                format!(
                    "the world data has no model catalog for the provider `{provider}` (ah-lib://{asset})"
                )
            } else {
                format!(
                    "every copy of ah-lib://{asset} is refused (the report's world-data lines say why)"
                )
            });
        };
        let world = &file.data;
        let assigned = world.tier(tier).ok_or_else(|| {
            format!("the world data assigns no `{tier}` model for the provider `{provider}`")
        })?;
        if let Some((entry, offered)) =
            first_offered_tier_model(catalog, &provider, world, assigned)
        {
            return Ok(TierUse {
                tier,
                model: offered,
                origin: TierOrigin::WorldData(WorldDataTier {
                    provider: provider.clone(),
                    asset: asset.clone(),
                    copy: format!("{} copy, {}", file.tier.label(), file.location),
                    entry: entry.to_string(),
                    as_of: assigned.fact.as_of.to_string(),
                }),
            });
        }
        Err(format!(
            "the built-in model catalog of {} offers none of the world data's `{tier}` models \
             for `{provider}` ({}, as of {})",
            self.agent_label(),
            assigned.models.join(", "),
            assigned.fact.as_of
        ))
    }
}

/// `agents.<agent>.model` for `agent` (any configuration spelling).
fn configured_agent_model(
    resolution: &AgentConfigResolution,
    agent: AgentSoftware,
) -> Option<String> {
    resolution
        .agents
        .iter()
        .find(|(spelling, _)| applies_to(Some(std::slice::from_ref(*spelling)), agent))
        .and_then(|(_, settings)| settings.model.as_ref())
        .map(|model| model.value.clone())
}

/// The model provider of the agent version whose built-in catalog is
/// `catalog`: the one its code fixes, or, for an agent whose provider is the
/// `<provider>/` prefix of its model (OpenCode), that prefix of
/// `configured_model`. `Err` says why there is none.
pub fn catalog_provider(
    catalog: &ModelCatalog,
    configured_model: Option<&str>,
) -> Result<String, String> {
    match catalog.provider {
        ModelProvider::Fixed(provider) => Ok(provider.to_string()),
        ModelProvider::ConfiguredModelPrefix => {
            let agent = config_agent_name(catalog.agent);
            let model = configured_model.ok_or_else(|| {
                format!(
                    "{agent}'s provider is the `<provider>/` prefix of its model, and the launch \
                     names no model (`--model` or agent-config.agents.{agent}.model)"
                )
            })?;
            match model.split_once('/') {
                Some((provider, _)) if !provider.is_empty() => Ok(provider.to_string()),
                _ => Err(format!(
                    "the model `{model}` names no provider (`<provider>/<model>`)"
                )),
            }
        }
    }
}

/// The first of a tier's world-data models (`assigned`, in its order of
/// preference, from `provider`'s catalog `world`) that the built-in catalog
/// `catalog` offers: the world-data entry and the name the agent is given.
/// A listed catalog is matched under the entry's world-data name, then the
/// model's id, then its aliases, and the agent gets the name its catalog
/// lists; an agent that takes any model of its provider gets the id
/// (`<provider>/<id>` when the provider is its model's prefix). The tier
/// resolver and the upkeep's tier-coverage check both match through this.
pub fn first_offered_tier_model<'w>(
    catalog: &ModelCatalog,
    provider: &str,
    world: &ProviderCatalog,
    assigned: &'w TierModels,
) -> Option<(&'w str, String)> {
    assigned.models.iter().find_map(|entry| {
        let model = world.model(entry)?;
        let offered = match (catalog.offer, catalog.provider) {
            (CatalogOffer::AnyProviderModel, ModelProvider::ConfiguredModelPrefix) => {
                Some(format!("{provider}/{}", model.id))
            }
            (CatalogOffer::AnyProviderModel, ModelProvider::Fixed(_)) => Some(model.id.clone()),
            (CatalogOffer::Listed(_), _) => {
                let mut names: Vec<&str> = vec![entry.as_str(), model.id.as_str()];
                names.extend(model.aliases.iter().map(String::as_str));
                names.into_iter().find(|name| catalog.offers(name)).map(str::to_string)
            }
        }?;
        Some((entry.as_str(), offered))
    })
}

/// What the tier-coverage check found for one agent version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TierCoverageFinding {
    /// The world data names models for `tier` and the version's built-in
    /// catalog offers none of them.
    MissingTierModel {
        /// The tier.
        tier: ModelTier,
        /// The world data's models for the tier, in its order of preference.
        world_models: Vec<String>,
    },
    /// The version could not be checked: its provider is unknown or its
    /// provider's world data has no copy in effect.
    Unchecked {
        /// Why.
        reason: String,
    },
}

/// One line of the tier-coverage check of the capability-model upkeep
/// (`specs/Agent-Capability-Model.md` § Configuration Facet, "The upkeep
/// check"; ACM-AREQ1): a facet-diff line ([`std::fmt::Display`]), such as
/// `codex 0.150.0: model tier strongest, world data: gpt-6-astra, not in the
/// release's catalog`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierCoverageLine {
    /// The agent.
    pub agent: AgentSoftware,
    /// The version checked (a recorded catalog's first version).
    pub version: String,
    /// What was found.
    pub finding: TierCoverageFinding,
}

impl std::fmt::Display for TierCoverageLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let agent = config_agent_name(self.agent);
        match &self.finding {
            TierCoverageFinding::MissingTierModel { tier, world_models } => write!(
                f,
                "{agent} {}: model tier {tier}, world data: {}, not in the release's catalog",
                self.version,
                world_models.join(", ")
            ),
            TierCoverageFinding::Unchecked { reason } => {
                write!(
                    f,
                    "{agent} {}: model tiers not checked: {reason}",
                    self.version
                )
            }
        }
    }
}

/// The tier-coverage check of one agent version: one line per tier (`fast`,
/// `balanced`, `strongest`) whose world-data models for the version's
/// provider the version's built-in catalog `catalog` offers none of, matched
/// as the tier resolver matches them ([`first_offered_tier_model`]). The
/// world data is read through `world`'s overlay chain; a tier the world data
/// does not assign gets no line. `configured_model` gives the provider of an
/// agent that takes it from its model (OpenCode follows its provider); a
/// version whose provider or provider catalog is unavailable gets one
/// [`TierCoverageFinding::Unchecked`] line. The check only reports.
pub fn tier_coverage(
    catalog: &ModelCatalog,
    version: &str,
    configured_model: Option<&str>,
    world: &AhLib,
) -> Vec<TierCoverageLine> {
    let line = |finding| TierCoverageLine {
        agent: catalog.agent,
        version: version.to_string(),
        finding,
    };
    let unchecked = |reason| vec![line(TierCoverageFinding::Unchecked { reason })];
    let provider = match catalog_provider(catalog, configured_model) {
        Ok(provider) => provider,
        Err(reason) => return unchecked(reason),
    };
    let Some(load) = load_provider_catalog(world, &provider) else {
        return unchecked(format!(
            "the provider `{provider}` is not a world-data catalog name"
        ));
    };
    let Some(file) = &load.loaded else {
        return unchecked(format!(
            "no copy of ah-lib://{} is in effect ({})",
            load.asset,
            if load.is_missing() {
                "there is none"
            } else {
                "every copy is refused"
            }
        ));
    };
    ModelTier::ALL
        .into_iter()
        .filter_map(|tier| {
            let assigned = file.data.tier(tier)?;
            first_offered_tier_model(catalog, &provider, &file.data, assigned)
                .is_none()
                .then(|| {
                    line(TierCoverageFinding::MissingTierModel {
                        tier,
                        world_models: assigned.models.clone(),
                    })
                })
        })
        .collect()
}

/// [`tier_coverage`] over every recorded built-in catalog
/// ([`MODEL_CATALOGS`]) whose provider the agent's code fixes, each checked
/// at the first version it holds for (an `Any` record as `any version`): the
/// upkeep workflow's sweep. A catalog whose provider is the configured
/// model's (OpenCode) offers every model of that provider, so it has nothing
/// to lack and is not swept.
pub fn recorded_tier_coverage(world: &AhLib) -> Vec<TierCoverageLine> {
    MODEL_CATALOGS
        .iter()
        .filter(|catalog| matches!(catalog.provider, ModelProvider::Fixed(_)))
        .flat_map(|catalog| {
            let versions: Vec<&str> = match catalog.versions {
                VersionScope::From(first) => vec![first],
                VersionScope::Exact(versions) => versions.to_vec(),
                VersionScope::Any | VersionScope::Except(_) => vec!["any version"],
            };
            versions
                .into_iter()
                .flat_map(|version| tier_coverage(catalog, version, None, world))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The `partial` loss of a tier with no model for `agent`; `runs` names what
/// runs on the session's model instead ("the subagent", "the command").
pub fn unresolved_tier_loss(
    tier: ModelTier,
    agent: AgentSoftware,
    reason: &str,
    runs: &str,
) -> String {
    format!(
        "model: the `{tier}` tier has no model for {} ({reason}); {runs} runs on the session's model",
        config_agent_name(agent)
    )
}

/// The report lines of the model tiers (module documentation): one per
/// configured `agent-config.model-tiers.<tier>.<agent>` value (`delivered`
/// naming the items that used it and that it overrides the world data,
/// `ignored` when it is for another agent or no item uses its tier), one per
/// world-data tier model an item used, and one per refused world-data copy.
pub fn report_model_tiers(
    resolution: &AgentConfigResolution,
    target: &TargetAgent,
    report: &mut LaunchReport,
) {
    let mut lines = Vec::new();
    for (tier, per_agent) in &resolution.model_tiers {
        for (agent, value) in per_agent {
            let key = format!("model-tiers.{tier}.{agent}");
            let for_target = applies_to(Some(std::slice::from_ref(agent)), target.agent);
            let used = report.configured_tier_uses(tier, agent).filter(|_| for_target);
            let (result, detail) = match used {
                Some(items) => (
                    ReportResult::Delivered,
                    format!(
                        "`{}` for {}; overrides the world data",
                        value.value,
                        items.join(", ")
                    ),
                ),
                None if !for_target => (ReportResult::Ignored, format!("for {agent} only")),
                None => (
                    ReportResult::Ignored,
                    format!("no command or subagent of this launch uses the `{tier}` tier"),
                ),
            };
            lines.push(ReportLine {
                key: format!("agent-config.{key}"),
                kind: "setting".to_string(),
                name: key,
                result,
                detail,
                native_name: None,
                layer: value.layer.to_string(),
                required: false,
            });
        }
    }
    for (used, items) in report.world_data_tier_uses() {
        let TierOrigin::WorldData(world) = &used.origin else {
            continue;
        };
        let via = if world.entry == used.model {
            String::new()
        } else {
            format!(" (the world data's `{}`)", world.entry)
        };
        lines.push(ReportLine {
            key: format!("ah-lib://{}#tiers.{}", world.asset, used.tier),
            kind: "world-data".to_string(),
            name: format!(
                "model-tiers.{}.{}",
                used.tier,
                config_agent_name(target.agent)
            ),
            result: ReportResult::Delivered,
            detail: format!(
                "`{}`{via} for {}; {}'s `{}` tier as of {}",
                used.model,
                items.join(", "),
                world.provider,
                used.tier,
                world.as_of
            ),
            native_name: None,
            layer: format!("world data ah-lib://{} ({})", world.asset, world.copy),
            required: false,
        });
    }
    for (asset, line) in report.world_data_refusals() {
        lines.push(ReportLine {
            key: format!("ah-lib://{asset}"),
            kind: "world-data".to_string(),
            name: asset.clone(),
            result: ReportResult::Ignored,
            detail: line.clone(),
            native_name: None,
            layer: "world data".to_string(),
            required: false,
        });
    }
    for line in lines {
        report.push(line);
    }
}

#[cfg(test)]
mod tests {
    //! The resolver on resolutions built by the real resolver from literal
    //! layer documents and on the world data embedded in this build; nothing
    //! is mocked.
    use super::*;
    use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
    use ah_config_types::sandbox_profiles::ConfigLayerView;

    fn resolution(layers: &[(&str, &str)]) -> AgentConfigResolution {
        let views: Vec<ConfigLayerView> = layers
            .iter()
            .map(|(tag, text)| ConfigLayerView {
                scope: ScopeRef::new(*tag, ConfigScopeTier::Configured),
                origin: None,
                document: serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap())
                    .unwrap(),
            })
            .collect();
        resolve_agent_config(&views, SessionPolicy::UNRESTRICTED, &NoConsent)
    }

    fn tiers<'a>(
        resolved: &'a AgentConfigResolution,
        agent: AgentSoftware,
        version: Option<&str>,
    ) -> ModelTiers<'a> {
        let target = TargetAgent::new(agent, version.map(str::to_string));
        ModelTiers::new(resolved, &target, &LaunchFacts::default())
    }

    /// `inherit`, a configured tier (any configuration spelling, the higher
    /// layer winning), a world-data tier, and an exact model.
    #[test]
    fn a_model_resolves_through_the_tiers() {
        let resolved = resolution(&[
            (
                "system",
                "[agent-config.model-tiers.fast]\nclaude = \"haiku\"\n\
                 [agent-config.model-tiers.strongest]\nclaude-code = \"opus-of-the-user\"\n",
            ),
            (
                "user",
                "[agent-config.model-tiers.fast]\nclaude = \"sonnet\"\n",
            ),
        ]);
        let claude = tiers(
            &resolved,
            AgentSoftware::Claude,
            Some("2.1.322 (Claude Code)"),
        );
        assert_eq!(claude.resolve(None), ModelChoice::Inherit);
        assert_eq!(claude.resolve(Some("inherit")), ModelChoice::Inherit);
        let model = |choice: ModelChoice| match choice {
            ModelChoice::Model { model, tier } => (model, tier.map(|used| used.origin)),
            other => panic!("{other:?}"),
        };
        let (fast, origin) = model(claude.resolve(Some("fast")));
        assert_eq!(fast, "sonnet");
        assert!(
            matches!(origin, Some(TierOrigin::Configured { ref layer, .. }) if layer.scope.tag == "user"),
            "{origin:?}"
        );
        assert_eq!(
            model(claude.resolve(Some("strongest"))).0,
            "opus-of-the-user"
        );
        let (balanced, origin) = model(claude.resolve(Some("balanced")));
        assert_eq!(balanced, "sonnet");
        assert!(
            matches!(origin, Some(TierOrigin::WorldData(_))),
            "{origin:?}"
        );
        assert_eq!(
            claude.resolve(Some("claude-opus-4-1")),
            ModelChoice::Model {
                model: "claude-opus-4-1".into(),
                tier: None
            }
        );
    }

    /// An agent with no recorded catalog, and a Codex of unknown version,
    /// have no world-data tier: `partial`, with the reason.
    #[test]
    fn no_catalog_is_an_unresolved_tier() {
        let resolved = resolution(&[]);
        for (agent, version, expected) in [
            (AgentSoftware::Grok, Some("1.0.77"), "grok 1.0.77"),
            (AgentSoftware::Codex, None, "codex (version unknown)"),
        ] {
            match tiers(&resolved, agent, version).resolve(Some("fast")) {
                ModelChoice::UnresolvedTier { tier, reason } => {
                    assert_eq!(tier, ModelTier::Fast);
                    assert!(
                        reason.contains("records no built-in model catalog")
                            && reason.contains(expected),
                        "{reason}"
                    );
                }
                other => panic!("{agent:?}: {other:?}"),
            }
        }
    }

    /// A configured value is always reported, as the override when used; a
    /// world-data tier only when an item used it.
    #[test]
    fn configured_and_world_data_tiers_are_reported() {
        let resolved = resolution(&[(
            "user",
            "[agent-config.model-tiers.balanced]\nclaude = \"sonnet-of-the-user\"\n",
        )]);
        let target = TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into()));
        let resolver = ModelTiers::new(&resolved, &target, &LaunchFacts::default());
        let mut report = LaunchReport::new("claude", Some("2.1.322".into()));
        for (tier, item) in [("balanced", "subagent planner"), ("fast", "subagent scout")] {
            let ModelChoice::Model {
                tier: Some(used), ..
            } = resolver.resolve(Some(tier))
            else {
                panic!("{tier} resolves");
            };
            report.use_model_tier(&used, item);
        }
        report_model_tiers(&resolved, &target, &mut report);
        let names: Vec<(&str, &str, ReportResult)> = report
            .lines
            .iter()
            .map(|line| (line.kind.as_str(), line.name.as_str(), line.result))
            .collect();
        assert_eq!(
            names,
            [
                (
                    "setting",
                    "model-tiers.balanced.claude",
                    ReportResult::Delivered
                ),
                (
                    "world-data",
                    "model-tiers.fast.claude",
                    ReportResult::Delivered
                ),
            ]
        );
        assert!(
            report.lines[0]
                .detail
                .contains("`sonnet-of-the-user` for subagent planner; overrides the world data"),
            "{:?}",
            report.lines[0]
        );
        assert!(
            report.lines[1].detail.contains("`haiku` for subagent scout")
                && report.lines[1].detail.contains("as of 2026-12-08"),
            "{:?}",
            report.lines[1]
        );
    }
}
