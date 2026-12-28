// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Lifecycle hooks**: the `[[agent-config.hooks]]` entries and the enabled
//! Extensions' `[[hooks]]` pieces, registered in the launched agent through
//! the `ah agent-hook run` shim (`specs/Shared-Agent-Configuration/Hooks.md`).
//!
//! # What the emitter does
//!
//! - Reads support, the registration form, the payload dialect and the
//!   agent's timeout caps **only** from the capability model's configuration
//!   facet (key `hooks`): an agent or version the facet does not record as
//!   delivering gets nothing, and each hook is reported with the facet's
//!   reason. An event the facet does not list as supported is refused per
//!   hook, with the facet's reason.
//! - Registers only hooks the resolution admitted: a hook a repository or
//!   workspace layer introduced or changed is withheld by the resolver until
//!   the user consents to its exact text (`README.md` § Security), and is
//!   reported `withheld` there, so no trust store is ever satisfied for an
//!   unconsented value.
//! - Writes the session's hook snapshot ([`session`]) into the session's own
//!   directory (rule 1) and registers one entry per hook running
//!   `ah agent-hook run --session <snapshot> --digest <sha256> <id>`
//!   ([`registration`]): a launch form the launcher merges after Agent
//!   Harbor's own hooks, or session-named files in the agent's managed home
//!   (rule 2), guarded by [`session::SESSION_ENV`].
//! - Writes the effective timeout (`min(timeout-secs, the agent's cap)`) into
//!   each entry and reports a clamp as `partial(timeout clamped to <n> s)`;
//!   a blocking hook on an agent whose `ask` is not supported is `partial`
//!   too, since the shim applies `ask` as `deny`.
//!
//! [`shim`] is the shim itself; [`native`] the per-agent translation.

pub mod native;
pub mod registration;
pub mod session;
pub mod shim;

use std::path::Path;

use ah_config_types::agent_config::{HookCommand, HookEvent, HookOnFailure};
use ah_config_types::policy_floor::ConfigScopeTier;
use ah_scenario_format::agent_question::config_facet::{
    ConfigSupport, HookDialect, HookRegistration, NativeForm,
};
use ah_scenario_format::agent_question::config_facet_records::HOOKS;

use super::delivery::{DeliveryPlanner, NativeSites};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{
    AgentConfigInputs, ConceptEmitter, ItemSource, NamedItem, TargetAgent, applies_to, shadow,
};
use native::{event_id, is_blocking, native_event};
use registration::{
    LaunchHookRegistration, ShimEntry, amp_plugin, antigravity_plugin_files, copilot_hooks_file,
    cursor_hooks_file, gemini_extension_files, goose_plugin_files, grok_hooks_file,
    opencode_plugin, qwen_extension_files, session_artifact_name, shim_argv,
};
use session::{FORMAT, SESSION_ENV, SESSION_FILE, SessionHook, SessionHooks, deadline_ms, digest};

/// The default `timeout-secs` (`Hooks.md` § Keys).
pub const DEFAULT_TIMEOUT_SECS: u32 = 60;

/// What a launch knows about running hooks: the `ah` the registrations run,
/// and the command execution shell a command string runs with
/// (`specs/Configuration.md` § Command execution shell), both fixed at
/// launch and recorded in the snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookRuntime {
    /// The `ah` program a registration runs (an absolute path at launch).
    pub ah_program: String,
    /// The interpreter and its arguments that the command string of a
    /// repository's or an unenrolled workspace's hook is appended to
    /// (`["sh", "-c"]`).
    pub command_shell: Vec<String>,
    /// The interpreter and its arguments for every other hook: of the user, an
    /// administrator, the invocation and an Extension.
    pub own_command_shell: Vec<String>,
}

impl HookRuntime {
    /// The interpreter of a command string that a layer of tier `tier` defines.
    pub fn shell_for(&self, tier: ConfigScopeTier) -> &[String] {
        match tier {
            ConfigScopeTier::Untrusted => &self.command_shell,
            ConfigScopeTier::Configured | ConfigScopeTier::InvokingUser => &self.own_command_shell,
        }
    }
}

impl Default for HookRuntime {
    fn default() -> Self {
        let command_shell = if cfg!(windows) {
            vec!["cmd".to_string(), "/C".to_string()]
        } else {
            vec!["sh".to_string(), "-c".to_string()]
        };
        Self {
            ah_program: "ah".to_string(),
            own_command_shell: command_shell.clone(),
            command_shell,
        }
    }
}

/// One hook, from the configuration section or an Extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookItem {
    /// The `id`.
    pub id: String,
    /// Where it came from.
    pub source: ItemSource,
    /// The neutral event.
    pub event: HookEvent,
    /// The neutral matcher.
    pub matcher: Option<String>,
    /// The command.
    pub command: HookCommand,
    /// `timeout-secs`.
    pub timeout_secs: Option<u32>,
    /// `on-failure`.
    pub on_failure: Option<HookOnFailure>,
    /// `agents`.
    pub agents: Option<Vec<String>>,
}

impl NamedItem for HookItem {
    fn item_name(&self) -> &str {
        &self.id
    }

    fn source(&self) -> &ItemSource {
        &self.source
    }
}

/// Every hook of the launch, configuration first (in resolution order), then
/// each Extension's in resolution order.
pub fn collect(inputs: &AgentConfigInputs<'_>) -> Vec<HookItem> {
    let mut items = Vec::new();
    for hook in &inputs.resolution.hooks {
        let (Some(event), Some(command)) = (hook.entry.event, hook.entry.command.clone()) else {
            // The resolver keeps only definitions, which carry both; a toggle
            // never reaches the list.
            continue;
        };
        items.push(HookItem {
            id: hook.name.clone(),
            source: ItemSource::Config(hook.defined_by.clone()),
            event,
            matcher: hook.entry.matcher.clone(),
            command,
            timeout_secs: hook.entry.timeout_secs,
            on_failure: hook.entry.on_failure,
            agents: hook.entry.agents.clone(),
        });
    }
    for extension in &inputs.extensions {
        let source = ItemSource::Extension {
            name: extension.name.to_string(),
            dir: extension.dir.to_path_buf(),
        };
        for hook in &extension.manifest.hooks {
            items.push(HookItem {
                id: hook.id.clone(),
                source: source.clone(),
                event: hook.event,
                matcher: hook.matcher.clone(),
                command: hook.command.clone(),
                timeout_secs: hook.timeout_secs,
                on_failure: hook.on_failure,
                agents: (!hook.agents.is_empty()).then(|| hook.agents.clone()),
            });
        }
    }
    items
}

/// The hooks emitter.
pub struct Hooks;

/// A hook accepted for registration, before placement.
struct Accepted {
    item: HookItem,
    native_event: &'static str,
    timeout_secs: u32,
    losses: Vec<String>,
}

fn line(item: &HookItem, result: ReportResult, detail: String) -> ReportLine {
    ReportLine {
        key: item.source.key("hooks", &item.id),
        kind: "hook".to_string(),
        name: item.id.clone(),
        result,
        detail,
        native_name: None,
        layer: item.source.describe(),
        required: false,
    }
}

fn refusal(support: ConfigSupport) -> Option<String> {
    match support {
        ConfigSupport::Supported | ConfigSupport::Partial(_) => None,
        ConfigSupport::Unsupported(reason) => Some(reason.to_string()),
        ConfigSupport::Unverified(reason) => Some(format!("unverified: {reason}")),
    }
}

impl ConceptEmitter for Hooks {
    fn concept(&self) -> &'static str {
        "hooks"
    }

    fn plan(
        &self,
        inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let items = shadow(collect(inputs), "hook", "hooks", report);
        if items.is_empty() {
            return;
        }
        let facet = target.facet(HOOKS);
        let form = match facet.native_form {
            Some(NativeForm::Hooks {
                registration,
                dialect,
                timeout_caps,
                ..
            }) => Some((registration, dialect, timeout_caps)),
            _ => None,
        };
        let mut accepted = Vec::new();
        for item in items {
            if !applies_to(item.agents.as_deref(), target.agent) {
                let agents = item.agents.clone().unwrap_or_default().join(", ");
                report.push(line(
                    &item,
                    ReportResult::Ignored,
                    format!("for {agents} only"),
                ));
                continue;
            }
            if let Some(reason) = refusal(facet.support) {
                report.push(line(&item, ReportResult::Unsupported, reason));
                continue;
            }
            let Some((_, dialect, caps)) = form else {
                report.push(line(
                    &item,
                    ReportResult::Unsupported,
                    "the capability model records no hook registration for this agent version"
                        .to_string(),
                ));
                continue;
            };
            let event = event_id(item.event);
            if let Some(reason) = refusal(facet.feature(event)) {
                report.push(line(
                    &item,
                    ReportResult::Unsupported,
                    format!("event `{event}`: {reason}"),
                ));
                continue;
            }
            let Some(native_event) = native_event(dialect, item.event) else {
                report.push(line(
                    &item,
                    ReportResult::Unsupported,
                    format!("event `{event}`: the agent has no native event for it"),
                ));
                continue;
            };
            let mut losses = Vec::new();
            if let ConfigSupport::Partial(loss) = facet.support {
                losses.push(loss.to_string());
            }
            if let ConfigSupport::Partial(loss) = facet.feature(event) {
                losses.push(format!("{event}: {loss}"));
            }
            let requested = item.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
            let cap = caps.iter().find(|(name, _)| *name == event).map(|(_, cap)| *cap);
            let timeout_secs = cap.map_or(requested, |cap| requested.min(cap));
            if timeout_secs < requested {
                losses.push(format!("timeout clamped to {timeout_secs} s"));
            }
            if is_blocking(item.event) && !facet.feature("ask").delivers() {
                losses.push(
                    "an `ask` answer is applied as `deny` (the agent's `ask` is not supported \
                     or not measured)"
                        .to_string(),
                );
            }
            accepted.push(Accepted {
                item,
                native_event,
                timeout_secs,
                losses,
            });
        }
        let Some((registration, dialect, _)) = form else {
            return;
        };
        if accepted.is_empty() {
            return;
        }
        register(
            inputs,
            target,
            delivery,
            report,
            registration,
            dialect,
            accepted,
        );
    }
}

/// The argv of the command of a hook from `source`: an argv array as given, a
/// string appended to the command execution shell of the layer that defines it
/// ([`HookRuntime::shell_for`]).
fn command_argv(command: &HookCommand, source: &ItemSource, runtime: &HookRuntime) -> Vec<String> {
    let tier = match source {
        ItemSource::Config(layer) => layer.scope.tier,
        ItemSource::Extension { .. } => ConfigScopeTier::Configured,
    };
    match command {
        HookCommand::Argv(argv) => argv.clone(),
        HookCommand::Shell(text) => {
            let mut argv = runtime.shell_for(tier).to_vec();
            argv.push(text.clone());
            argv
        }
    }
}

/// A file form's files: each path relative to the directory it is placed
/// in, and its bytes.
type FormFiles = Vec<(String, Vec<u8>)>;

/// Where a file form goes, and the files: `sites` names the directory under
/// the managed home (rule 2) or the workspace (rule 3).
fn file_form(
    registration: HookRegistration,
    name: &str,
    entries: &[ShimEntry],
) -> Option<(NativeSites, FormFiles)> {
    let home = |dir: &'static str| NativeSites {
        launch: None,
        home: Some(dir),
        workspace: None,
    };
    Some(match registration {
        HookRegistration::GeminiExtension => (
            home(".gemini/extensions"),
            gemini_extension_files(name, entries),
        ),
        HookRegistration::QwenExtension => (
            home(".qwen/extensions"),
            qwen_extension_files(name, entries),
        ),
        HookRegistration::GrokHooksFile => (
            home(".grok/hooks"),
            vec![(format!("{name}.json"), grok_hooks_file(entries))],
        ),
        HookRegistration::CopilotHooksFile => (
            home(".copilot/hooks"),
            vec![(format!("{name}.json"), copilot_hooks_file(entries))],
        ),
        HookRegistration::GoosePlugin => {
            (home(".agents/plugins"), goose_plugin_files(name, entries))
        }
        HookRegistration::AntigravityPlugin => (
            home(".gemini/config/plugins"),
            antigravity_plugin_files(name, entries),
        ),
        // The user-level `~/.cursor/hooks.json` is one document that Agent
        // Harbor's own turn hooks are merged into, which delivery never
        // edits; the project file in the workspace is the session's, when
        // it is untracked and absent (rule 3).
        HookRegistration::CursorProjectHooks => (
            NativeSites {
                launch: None,
                home: None,
                workspace: Some(".cursor"),
            },
            vec![("hooks.json".to_string(), cursor_hooks_file(entries))],
        ),
        HookRegistration::OpenCodePlugin => (
            home(".config/opencode/plugins"),
            vec![(format!("{name}.ts"), opencode_plugin(entries))],
        ),
        HookRegistration::AmpPlugin => (
            home(".config/amp/plugins"),
            vec![(format!("{name}.ts"), amp_plugin(entries))],
        ),
        HookRegistration::ClaudeSettingsFlag
        | HookRegistration::CodexConfigFlag
        | HookRegistration::MuseConfigFlag
        | HookRegistration::ZcodeConfig => return None,
    })
}

/// Why ZCode's hooks are not registered (`Hooks.md` § Native registration):
/// the facet records it, and this guards a facet that says otherwise.
const ZCODE_NO_LOCATION: &str = "no-session-private-location: ZCode reads configuration hooks \
     from ~/.zcode/cli/config.json, one file the agent's sessions share and the launcher \
     rewrites, and from the workspace configuration, whose hooks run only once `zcode hooks \
     trust grant` has recorded them";

/// Snapshot, registration and report lines for the accepted hooks.
#[allow(clippy::too_many_arguments)]
fn register(
    inputs: &AgentConfigInputs<'_>,
    target: &TargetAgent,
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
    registration: HookRegistration,
    dialect: HookDialect,
    accepted: Vec<Accepted>,
) {
    let session_dir = delivery.context().session_dir.clone();
    let session = session_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session_file = session_dir.join(SESSION_FILE);
    let artifact_name = session_artifact_name(&session);
    // A file form is read by every run of the agent that reads its
    // directory: the managed home's other sessions, or, for a workspace
    // file, any run in the workspace.
    let shared_location = file_form(registration, &artifact_name, &[]).is_some();
    let snapshot = SessionHooks {
        format: FORMAT,
        session: session.clone(),
        agent: target.agent.cli_arg().to_string(),
        agent_version: target.version.clone(),
        dialect: dialect.id().to_string(),
        shared_location,
        hooks: accepted
            .iter()
            .map(|hook| SessionHook {
                id: hook.item.id.clone(),
                key: hook.item.source.key("hooks", &hook.item.id),
                event: hook.item.event,
                matcher: hook.item.matcher.clone(),
                argv: command_argv(&hook.item.command, &hook.item.source, &inputs.hook_runtime),
                timeout_secs: hook.timeout_secs,
                deadline_ms: deadline_ms(hook.timeout_secs),
                on_failure: hook.item.on_failure.unwrap_or(HookOnFailure::Allow),
            })
            .collect(),
    };
    let bytes = snapshot.to_bytes();
    let snapshot_digest = digest(&bytes);
    let session_file_text = session_file.to_string_lossy().into_owned();
    let entries: Vec<ShimEntry> = accepted
        .iter()
        .map(|hook| ShimEntry {
            hook_id: hook.item.id.clone(),
            event: hook.item.event,
            native_event: hook.native_event,
            argv: shim_argv(
                &inputs.hook_runtime.ah_program,
                &session_file_text,
                &snapshot_digest,
                &hook.item.id,
            ),
            timeout_secs: hook.timeout_secs,
        })
        .collect();

    let placed = match file_form(registration, &artifact_name, &entries) {
        Some((sites, files)) => place_files(delivery, sites, files).map(|path| {
            delivery.set_env(SESSION_ENV, session.as_str());
            format!("registered in {}", path.display())
        }),
        None if registration == HookRegistration::ZcodeConfig => Err(ZCODE_NO_LOCATION.to_string()),
        None => {
            delivery.set_launch_hooks(LaunchHookRegistration {
                registration,
                entries,
            });
            Ok("registered with the agent's launch, after Agent Harbor's own hooks".to_string())
        }
    };
    match placed {
        Ok(where_) => {
            delivery.place_in_session_dir(Path::new(SESSION_FILE), bytes);
            for hook in accepted {
                let result = if hook.losses.is_empty() {
                    ReportResult::Delivered
                } else {
                    ReportResult::Partial
                };
                let mut detail = format!("{} on {}", where_, hook.native_event);
                for loss in &hook.losses {
                    detail.push_str("; ");
                    detail.push_str(loss);
                }
                report.push(line(&hook.item, result, detail));
            }
        }
        Err(reason) => {
            for hook in accepted {
                report.push(line(&hook.item, ReportResult::Unsupported, reason.clone()));
            }
        }
    }
}

/// Place a file form at the first of `sites` that offers a location; the
/// first file's path, or the reason none could be placed.
fn place_files(
    delivery: &mut DeliveryPlanner<'_>,
    sites: NativeSites,
    files: FormFiles,
) -> Result<std::path::PathBuf, String> {
    let mut first = None;
    for (relative, contents) in files {
        let placement = delivery
            .place(&sites, Path::new(&relative), contents)
            .map_err(|not_placed| not_placed.reason())?;
        first.get_or_insert(placement.path);
    }
    first.ok_or_else(|| "nothing to register".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::agent_config::LayerRef;
    use ah_config_types::policy_floor::ScopeRef;

    /// A command string runs under the interpreter of the layer that defines
    /// it, an Extension's under the user's. A list of arguments has none.
    #[test]
    fn a_command_string_runs_under_the_interpreter_of_its_layer() {
        let runtime = HookRuntime {
            command_shell: vec!["repo-sh".to_string(), "-c".to_string()],
            own_command_shell: vec!["own-sh".to_string(), "-c".to_string()],
            ..HookRuntime::default()
        };
        let layer = |tier| {
            ItemSource::Config(LayerRef {
                scope: ScopeRef::new("a-layer", tier),
                origin: None,
            })
        };
        let extension = ItemSource::Extension {
            name: "an-extension".to_string(),
            dir: "an-extension".into(),
        };
        for (source, shell) in [
            (layer(ConfigScopeTier::Untrusted), "repo-sh"),
            (layer(ConfigScopeTier::Configured), "own-sh"),
            (layer(ConfigScopeTier::InvokingUser), "own-sh"),
            (extension, "own-sh"),
        ] {
            let string = HookCommand::Shell("a".to_string());
            assert_eq!(
                command_argv(&string, &source, &runtime),
                [shell, "-c", "a"],
                "{source:?}"
            );
            let list = HookCommand::Argv(vec!["a".to_string()]);
            assert_eq!(command_argv(&list, &source, &runtime), ["a"], "{source:?}");
        }
    }
}
