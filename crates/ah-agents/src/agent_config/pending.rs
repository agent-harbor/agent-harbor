// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reports for the concepts whose emitters do not exist yet, so a configured
//! value is never silently dropped (`specs/Shared-Agent-Configuration/README.md`
//! § "Capability facets and the launch report": `unverified` is the honest
//! default and delivers nothing).
//!
//! Every value set for one of these concepts gets an `unsupported` line whose
//! detail names the milestone that brings its emitter. A `required = true`
//! item among them therefore fails the launch, as an undeliverable required
//! item must. When a concept's module lands (`hooks.rs`,
//! `permissions.rs`), it replaces
//! that concept's entry in [`super::EMITTERS`]; the [`PendingConcept`] for it
//! is then deleted from here.

use ah_scenario_format::agent_question::config_facet::ConfigSupport;

use super::delivery::DeliveryPlanner;
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{AgentConfigInputs, ConceptEmitter, ItemSource, TargetAgent, applies_to};

/// A concept with no emitter yet.
pub struct PendingConcept {
    concept: &'static str,
    milestone: &'static str,
    collect: fn(&AgentConfigInputs<'_>, &TargetAgent) -> Vec<PendingItem>,
}

/// One value of a pending concept.
pub struct PendingItem {
    key: String,
    /// The key the capability model's configuration facet records the value
    /// under, relative to `agent-config.` (`rules`, `env`, `effort`).
    facet_key: String,
    kind: &'static str,
    name: String,
    layer: String,
    required: bool,
    /// The item's `agents` list when it excludes the launched agent: the item
    /// is reported `ignored` ("for … only"), not `unsupported`.
    excluded_by: Option<Vec<String>>,
}

impl PendingConcept {
    /// The report's reason: the capability model's support of the item's key
    /// in the launched agent (the only source of support), and that no
    /// emitter delivers the concept yet.
    fn detail(&self, item: &PendingItem, target: &TargetAgent) -> String {
        let not_yet = format!(
            "Agent Harbor does not deliver {} to any agent yet ({})",
            self.concept, self.milestone
        );
        match target.facet(&item.facet_key).support {
            ConfigSupport::Unverified(reason) => format!("unverified: {reason}; {not_yet}"),
            ConfigSupport::Unsupported(reason) => format!("{reason}; {not_yet}"),
            ConfigSupport::Supported | ConfigSupport::Partial(_) => not_yet,
        }
    }
}

impl ConceptEmitter for PendingConcept {
    fn concept(&self) -> &'static str {
        self.concept
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        _delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        for item in (self.collect)(inputs, target) {
            if let Some(agents) = item.excluded_by {
                report.push(ReportLine {
                    key: item.key,
                    kind: item.kind.to_string(),
                    name: item.name,
                    result: ReportResult::Ignored,
                    detail: format!("for {} only", agents.join(", ")),
                    native_name: None,
                    layer: item.layer,
                    required: item.required,
                });
                continue;
            }
            let detail = self.detail(&item, target);
            report.push(ReportLine {
                key: item.key,
                kind: item.kind.to_string(),
                name: item.name,
                result: ReportResult::Unsupported,
                detail,
                native_name: None,
                layer: item.layer,
                required: item.required,
            });
        }
    }
}

fn item(
    source: &ItemSource,
    section: &str,
    kind: &'static str,
    name: &str,
    required: bool,
) -> PendingItem {
    PendingItem {
        key: source.key(section, name),
        facet_key: section.to_string(),
        kind,
        name: name.to_string(),
        layer: source.describe(),
        required,
        excluded_by: None,
    }
}

/// [`item`], marked `ignored` when `agents` excludes `target` (an absent or
/// empty list is every agent).
fn filtered_item(
    source: &ItemSource,
    section: &str,
    kind: &'static str,
    name: &str,
    required: bool,
    agents: Option<&[String]>,
    target: &TargetAgent,
) -> PendingItem {
    let mut pending = item(source, section, kind, name, required);
    if !applies_to(agents, target.agent) {
        pending.excluded_by = agents.map(<[String]>::to_vec);
    }
    pending
}

/// A setting recorded in the facet under its own key.
fn setting(key: &str, layer: String) -> PendingItem {
    setting_under(key, key, layer)
}

/// A setting whose key has a per-value part (`env.<NAME>`,
/// `model-tiers.<tier>.<agent>`), recorded in the facet under `facet_key`.
fn setting_under(facet_key: &str, key: &str, layer: String) -> PendingItem {
    PendingItem {
        key: format!("agent-config.{key}"),
        facet_key: facet_key.to_string(),
        kind: "setting",
        name: key.to_string(),
        layer,
        required: false,
        excluded_by: None,
    }
}

/// `[[agent-config.hooks]]` and the Extensions' `[[hooks]]`.
pub static HOOKS: PendingConcept = PendingConcept {
    concept: "hooks",
    milestone: "SAC-M5",
    collect: |inputs, target| {
        let mut items = Vec::new();
        for hook in &inputs.resolution.hooks {
            let source = ItemSource::Config(hook.defined_by.clone());
            items.push(filtered_item(
                &source,
                "hooks",
                "hook",
                &hook.name,
                false,
                hook.entry.agents.as_deref(),
                target,
            ));
        }
        for extension in &inputs.extensions {
            let source = extension_source(extension);
            for hook in &extension.manifest.hooks {
                items.push(filtered_item(
                    &source,
                    "hooks",
                    "hook",
                    &hook.id,
                    false,
                    Some(&hook.agents),
                    target,
                ));
            }
        }
        items
    },
};

/// `agent-config.skills.<name>` and `agent-config.mcp-servers.<name>`. (An
/// Extension's own `[[skills]]` and `[[mcp_servers]]` are delivered by the
/// Extensions translator, `crate::extensions_translate`.)
pub static SKILLS_AND_MCP: PendingConcept = PendingConcept {
    concept: "configuration-declared skills and MCP servers",
    milestone: "no milestone of the plan schedules it yet",
    collect: |inputs, _target| {
        let mut items = Vec::new();
        for (name, skill) in &inputs.resolution.skills {
            let source = ItemSource::Config(skill.defined_by.clone());
            items.push(item(
                &source,
                "skills",
                "skill",
                name,
                skill.entry.required == Some(true),
            ));
        }
        for (name, server) in &inputs.resolution.mcp_servers {
            let source = ItemSource::Config(server.defined_by.clone());
            items.push(item(
                &source,
                "mcp-servers",
                "mcp-server",
                name,
                server.entry.required == Some(true),
            ));
        }
        items
    },
};

/// `agent-config.permissions`.
pub static PERMISSIONS: PendingConcept = PendingConcept {
    concept: "permission rules and approval modes",
    milestone: "SAC-M6",
    collect: |inputs, _target| {
        let permissions = &inputs.resolution.permissions;
        let mut items = Vec::new();
        for (list, rules) in [
            ("allow", &permissions.allow),
            ("ask", &permissions.ask),
            ("deny", &permissions.deny),
        ] {
            for rule in rules {
                let mut line = setting(&format!("permissions.{list}"), rule.layer.to_string());
                line.name = format!("permissions.{list} {}", rule.value);
                items.push(line);
            }
        }
        if let Some(mode) = &permissions.approval_mode {
            items.push(setting("permissions.approval-mode", mode.layer.to_string()));
        }
        if let Some(strict) = &permissions.strict {
            items.push(setting("permissions.strict", strict.layer.to_string()));
        }
        items
    },
};

fn extension_source(extension: &super::ExtensionInput<'_>) -> ItemSource {
    ItemSource::Extension {
        name: extension.name.to_string(),
        dir: extension.dir.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    //! The pending concepts' report lines, from a real resolution of a real
    //! layer document; nothing is mocked and nothing is written.
    use super::*;
    use crate::agent_config::delivery::{AgentHome, DeliveryContext};
    use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
    use ah_config_types::sandbox_profiles::ConfigLayerView;
    use ah_domain_types::AgentSoftware;

    fn plan_for(toml_text: &str, agent: AgentSoftware) -> LaunchReport {
        let document =
            serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
                .expect("TOML as JSON");
        let layer = ConfigLayerView {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            origin: None,
            document,
        };
        let resolution = resolve_agent_config(
            std::slice::from_ref(&layer),
            SessionPolicy::UNRESTRICTED,
            &NoConsent,
        );
        assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
        let root = tempfile::tempdir().expect("tempdir");
        let context = DeliveryContext {
            session_dir: root.path().join("session"),
            home: AgentHome::Managed(root.path().join("home")),
            workspace: root.path().join("workspace"),
            first_turn: true,
        };
        let inputs = AgentConfigInputs {
            resolution: &resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
        };
        let plan = crate::agent_config::plan(&inputs, &TargetAgent::new(agent, None), &context);
        assert!(plan.delivery.is_empty(), "a pending concept writes nothing");
        assert!(!root.path().join("home").exists() && !root.path().join("session").exists());
        plan.report
    }

    /// A hook for Gemini CLI only (hooks are SAC-M5's) and a required skill
    /// (configuration-declared skills have no emitter scheduled yet).
    const PENDING_FOR_GEMINI: &str = r#"
[[agent-config.hooks]]
id = "audit"
event = "stop"
command = "./audit.sh"
agents = ["gemini"]

[agent-config.skills.notes]
path = "~/skills/notes"
required = true
"#;

    #[test]
    fn a_pending_item_is_unsupported_naming_its_milestone() {
        let report = plan_for(PENDING_FOR_GEMINI, AgentSoftware::Gemini);
        let hook = report.lines.iter().find(|l| l.name == "audit").expect("the hook is reported");
        assert_eq!(hook.result, ReportResult::Unsupported, "{hook:?}");
        assert!(hook.detail.contains("SAC-M5"), "{hook:?}");
        assert!(
            hook.detail.starts_with("unverified: no capability record"),
            "the reason is the capability model's: {hook:?}"
        );
        let skill = report.lines.iter().find(|l| l.name == "notes").expect("the skill is reported");
        assert_eq!(skill.result, ReportResult::Unsupported, "{skill:?}");
        assert!(
            skill.fails_launch(),
            "a required pending item fails the launch"
        );
    }

    #[test]
    fn a_pending_item_for_other_agents_is_ignored_not_dropped() {
        let report = plan_for(PENDING_FOR_GEMINI, AgentSoftware::Claude);
        let hook = report.lines.iter().find(|l| l.name == "audit").expect("reported, not dropped");
        assert_eq!(hook.result, ReportResult::Ignored, "{hook:?}");
        assert_eq!(hook.detail, "for gemini only");
        assert!(
            !hook.fails_launch(),
            "an ignored item never fails the launch"
        );
    }
}
