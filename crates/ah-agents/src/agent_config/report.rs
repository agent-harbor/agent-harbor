// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **launch report** of the implicit `agent-config` Extension
//! (`specs/Shared-Agent-Configuration/README.md` § "Capability facets and the
//! launch report"; `specs/CLI/agent-config.md`).
//!
//! One line per item or setting, saying what became of it in the launched
//! agent: `delivered`, `partial` (with what is lost), `unsupported` (with the
//! reason), `withheld` (waiting for consent, or refused under a third-party
//! grant) or `ignored` (shadowed, not for this agent, or a value the section's
//! rules ignore), and the native name a command got. The same report is
//! printed by `ah <agent> --show-agent-config`, recorded with the session,
//! and printed by `ah agent-config preview` without launching anything.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ah_world_data::ModelTier;
use serde::{Deserialize, Serialize};

use super::model_tiers::{TierOrigin, TierUse, WorldDataTier};

/// What became of one item or setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReportResult {
    /// In effect in the agent, in its native form.
    Delivered,
    /// In effect, with a loss the line's detail names.
    Partial,
    /// Not delivered: the agent cannot host it, the host has not verified that
    /// it can, or no location was available. The detail is the reason.
    Unsupported,
    /// A security-critical value withheld for consent or refused under a
    /// third-party grant.
    Withheld,
    /// Not applied by design: shadowed by a higher source, restricted to other
    /// agents, or ignored by the section's own rules.
    Ignored,
}

impl ReportResult {
    /// The spelling the text report and `--json` use.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Partial => "partial",
            Self::Unsupported => "unsupported",
            Self::Withheld => "withheld",
            Self::Ignored => "ignored",
        }
    }

    /// Whether the item reached the agent (fully or with a loss).
    pub const fn reached_agent(self) -> bool {
        matches!(self, Self::Delivered | Self::Partial)
    }
}

/// The [`ReportLine::layer`] of a line whose value no configuration layer
/// set: Agent Harbor delivers the spec's default for it (`instructions.rs`
/// for `agents-md`, `agent_sandbox.rs` for a `network` with no value in
/// effect).
pub const DEFAULT_LAYER: &str = "default";

/// One line of the report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportLine {
    /// The value's dotted key: `agent-config.commands.review` for the
    /// configuration section, `extensions.<extension>.commands.review` for an
    /// Extension's piece.
    pub key: String,
    /// The item kind: `command`, `rule`, `subagent`, `hook`, `setting`, …
    pub kind: String,
    /// The item's name as the report shows it (`review`, `git:summary`,
    /// `permissions.deny`).
    pub name: String,
    /// What became of it.
    pub result: ReportResult,
    /// The loss, the reason, or what was delivered.
    pub detail: String,
    /// What the user types in the agent, for a delivered command or subagent.
    pub native_name: Option<String>,
    /// Where the item came from: a configuration layer or an Extension.
    pub layer: String,
    /// Whether the item is marked `required = true`.
    pub required: bool,
}

impl ReportLine {
    /// Whether this line fails the launch: a `required` item that did not
    /// reach the agent.
    pub fn fails_launch(&self) -> bool {
        self.required && !self.result.reached_agent() && self.result != ReportResult::Ignored
    }
}

/// The launch report for one agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchReport {
    /// The agent, as `--agent` spells it.
    pub agent: String,
    /// The agent version the report was computed for, when known.
    pub agent_version: Option<String>,
    /// One line per item or setting, in a stable order.
    pub lines: Vec<ReportLine>,
    /// The model tiers the delivered items used, each with the item
    /// (`subagent <name>`, `command <native name>`). Recorded by the emitters
    /// and read by the model-tier lines
    /// (`super::model_tiers::report_model_tiers`); not part of the report's
    /// text or JSON.
    #[serde(skip)]
    tier_uses: Vec<(TierUse, String)>,
    /// The refused world-data copies the tier resolver read, as
    /// `(asset, report line)`; read by the model-tier lines.
    #[serde(skip)]
    world_data_refusals: BTreeSet<(String, String)>,
}

impl LaunchReport {
    /// An empty report for `agent`.
    pub fn new(agent: impl Into<String>, agent_version: Option<String>) -> Self {
        Self {
            agent: agent.into(),
            agent_version,
            lines: Vec::new(),
            tier_uses: Vec::new(),
            world_data_refusals: BTreeSet::new(),
        }
    }

    /// Record that `item` (`subagent <name>`, `command /<name>`) was
    /// delivered with the model `used` resolved a tier to.
    pub fn use_model_tier(&mut self, used: &TierUse, item: impl Into<String>) {
        self.tier_uses.push((used.clone(), item.into()));
    }

    /// The items that used `tier` through the configured
    /// `model-tiers.<tier>.<agent>` value keyed by the spelling `agent`, in
    /// name order, or `None` when none did.
    pub fn configured_tier_uses(&self, tier: &str, agent: &str) -> Option<Vec<String>> {
        let items: BTreeSet<&String> = self
            .tier_uses
            .iter()
            .filter(|(used, _)| {
                used.tier.as_str() == tier
                    && matches!(&used.origin, TierOrigin::Configured { agent: spelling, .. } if spelling == agent)
            })
            .map(|(_, item)| item)
            .collect();
        (!items.is_empty()).then(|| items.into_iter().cloned().collect())
    }

    /// Each world-data tier model the items used, with the items that used
    /// it in name order; in tier order.
    pub fn world_data_tier_uses(&self) -> Vec<(TierUse, Vec<String>)> {
        let mut grouped: BTreeMap<(ModelTier, String, WorldDataTier), BTreeSet<String>> =
            BTreeMap::new();
        for (used, item) in &self.tier_uses {
            if let TierOrigin::WorldData(world) = &used.origin {
                grouped
                    .entry((used.tier, used.model.clone(), world.clone()))
                    .or_default()
                    .insert(item.clone());
            }
        }
        grouped
            .into_iter()
            .map(|((tier, model, world), items)| {
                (
                    TierUse {
                        tier,
                        model,
                        origin: TierOrigin::WorldData(world),
                    },
                    items.into_iter().collect(),
                )
            })
            .collect()
    }

    /// Record a refused copy of the world-data file `asset` and its report
    /// line (`ah_world_data::WorldDataLoad::report_lines`).
    pub fn note_world_data_refusal(&mut self, asset: &str, line: &str) {
        self.world_data_refusals.insert((asset.to_string(), line.to_string()));
    }

    /// The refused world-data copies recorded, as `(asset, report line)`.
    pub fn world_data_refusals(&self) -> impl Iterator<Item = &(String, String)> {
        self.world_data_refusals.iter()
    }

    /// Add a line.
    pub fn push(&mut self, line: ReportLine) {
        self.lines.push(line);
    }

    /// The lines that fail the launch (`required` items not delivered).
    pub fn launch_failures(&self) -> Vec<&ReportLine> {
        self.lines.iter().filter(|line| line.fails_launch()).collect()
    }

    /// Whether the report has nothing to say: no configuration and no piece.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The report as aligned text, one line per item:
    /// `command review   delivered   /review   (user layer)`.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        let version = self.agent_version.as_deref().unwrap_or("version unknown");
        let _ = writeln!(
            out,
            "agent-config launch report for {} ({version}):",
            self.agent
        );
        if self.lines.is_empty() {
            let _ = writeln!(out, "  (nothing configured)");
            return out;
        }
        let label = |line: &ReportLine| format!("{} {}", line.kind, line.name);
        let label_width = self.lines.iter().map(|l| label(l).chars().count()).max().unwrap_or(0);
        let result_width = self.lines.iter().map(|l| l.result.id().len()).max().unwrap_or(0);
        for line in &self.lines {
            let mut detail = String::new();
            if let Some(native) = &line.native_name {
                detail.push_str(native);
                if !line.detail.is_empty() {
                    detail.push_str("  ");
                }
            }
            detail.push_str(&line.detail);
            let required = if line.required { " [required]" } else { "" };
            let _ = writeln!(
                out,
                "  {:<label_width$}  {:<result_width$}  {}  ({}){required}",
                label(line),
                line.result.id(),
                detail,
                line.layer,
            );
        }
        out
    }

    /// The report as the `--json` shape of `specs/CLI/agent-config.md`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "agent": self.agent,
            "agent_version": self.agent_version,
            "items": self.lines.iter().map(|line| serde_json::json!({
                "key": line.key,
                "kind": line.kind,
                "result": line.result.id(),
                "detail": line.detail,
                "native_name": line.native_name,
                "layer": line.layer,
                "required": line.required,
            })).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(result: ReportResult, required: bool) -> ReportLine {
        ReportLine {
            key: "agent-config.commands.review".into(),
            kind: "command".into(),
            name: "review".into(),
            result,
            detail: String::new(),
            native_name: None,
            layer: "user layer".into(),
            required,
        }
    }

    #[test]
    fn only_required_items_that_did_not_reach_the_agent_fail_the_launch() {
        assert!(line(ReportResult::Unsupported, true).fails_launch());
        assert!(line(ReportResult::Withheld, true).fails_launch());
        assert!(!line(ReportResult::Partial, true).fails_launch());
        assert!(!line(ReportResult::Delivered, true).fails_launch());
        assert!(!line(ReportResult::Unsupported, false).fails_launch());
        assert!(
            !line(ReportResult::Ignored, true).fails_launch(),
            "a shadowed item is not lost"
        );
    }

    #[test]
    fn text_and_json_carry_every_field() {
        let mut report = LaunchReport::new("claude", Some("2.1.322".into()));
        let mut delivered = line(ReportResult::Delivered, false);
        delivered.native_name = Some("/review".into());
        report.push(delivered);
        let text = report.render_text();
        assert!(text.contains("command review"), "{text}");
        assert!(text.contains("delivered"), "{text}");
        assert!(text.contains("/review"), "{text}");
        assert!(text.contains("(user layer)"), "{text}");
        let json = report.to_json();
        assert_eq!(json["items"][0]["result"], "delivered");
        assert_eq!(json["items"][0]["native_name"], "/review");
    }
}
