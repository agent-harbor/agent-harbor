// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The skills and MCP servers a launch hands the Cursor launchers, delivered
//! under the spec's delivery rules (SEC-914;
//! `specs/Shared-Agent-Configuration/README.md` § "Delivery: where
//! translated artifacts go").
//!
//! A launch carries them in [`super::LaunchFacts::skills`] and
//! [`super::LaunchFacts::mcp_servers`]: an enabled Extension's `[[skills]]`
//! and `[[mcp_servers]]` (the Extensions translator hands the Cursor
//! launchers these through the launch configuration and writes no file of
//! its own, `crate::extensions_translate::TranslationOutcome::for_local_launch`),
//! the servers of `--mcp` and `--mcp-config`, and the desktop automation
//! skill and server. For `ah cursor` (the Cursor CLI) and `ah cursor-gui`
//! (the Cursor GUI) this module is their only delivery: neither launcher
//! writes a skill or an MCP server itself. Every other agent's launcher
//! still delivers its own, and gets no line here.
//!
//! - **Skills** go to `~/.cursor/skills/<name>/SKILL.md` of a home Agent
//!   Harbor manages (rule 2), created exclusively and removed at teardown.
//!   Both launchers read skills from the home (the Cursor GUI from the home
//!   only: `crate::cursor_gui_app`, "User-level sources"); with the user's
//!   own home (a host-home Cursor CLI launch, and every `ah cursor-gui`
//!   launch, whose application runs with the user's home) there is no
//!   location, and each skill is `unsupported`
//!   ([`super::delivery::NO_SESSION_PRIVATE_LOCATION`]). A skill is never
//!   written as a rule: Cursor reads `.cursor/rules/**/*.mdc` only.
//! - **MCP servers** are written into `~/.cursor/mcp.json` of a managed
//!   home (rule 2, [`super::keyed_files`]), each as a whole entry under
//!   `mcpServers`, and taken out again at teardown while each is still
//!   exactly what delivery wrote. The managed home is shared by every
//!   session of the agent, so a server whose name the file already has
//!   (another session's, or the user's) is `location-occupied`: it is
//!   reported, not delivered, and its entry is left exactly as it is, even
//!   when it is identical to the launch's, because teardown of the session
//!   that wrote it removes it. On Unix, delivery and teardown
//!   hold an exclusive lock on `~/.cursor` from the read to the replace.
//!   With the user's own home they go to the workspace's `.cursor/mcp.json`
//!   (rule 3) only when no such file exists or is tracked: it is created
//!   exclusively, excluded from git for the session and removed at
//!   teardown. A file that is there already belongs to the repository or
//!   the user and is never rewritten: each server is then `unsupported`
//!   with the planner's reason (`location-occupied`, or `location-unsafe`
//!   for a path through a symbolic link).

use std::collections::BTreeMap;
use std::path::Path;

use ah_domain_types::AgentSoftware;
use serde_json::{Map, Value};

use super::delivery::{AgentHome, DeliveryPlanner, LOCATION_OCCUPIED, NativeSites, NotPlaced};
use super::keyed_files::{KeyedFile, KeyedFormat, KeyedMerge, entry_names};
use super::report::{LaunchReport, ReportLine, ReportResult};
use super::{AgentConfigInputs, ConceptEmitter, TargetAgent};
use crate::mcp_config::McpServerConfig;

/// The skills and MCP servers handed to a Cursor launcher's launch.
pub struct LaunchSkillsAndMcp;

/// The report's `layer` for an item the launch itself carries (an
/// Extension's piece as its translator handed it over, a command-line
/// server, the desktop automation pieces).
pub const LAUNCH_LAYER: &str = "launch";

/// The skill directory both Cursor launchers read, relative to the home.
pub const CURSOR_SKILLS_DIR: &str = ".cursor/skills";

/// The MCP configuration file both Cursor launchers read: relative to the
/// home at the user level, and to the workspace at the project level.
pub const CURSOR_MCP_FILE: &str = ".cursor/mcp.json";

/// The table of [`CURSOR_MCP_FILE`] that holds one entry per MCP server.
const MCP_SERVERS_TABLE: &str = "mcpServers";

/// Where `agent`'s launch skills can go, or `None` when this module does
/// not deliver them for `agent` (its own launcher does).
///
/// Only the user-level location: Cursor 3.35 reads skills from
/// `$HOME/.cursor/skills` and `$HOME/.agents/skills` alone (its bundle,
/// `crate::cursor_gui_app`), and the Cursor CLI's user-level location is the
/// same `~/.cursor/skills`. There is no rule-3 site.
pub fn skill_sites(agent: AgentSoftware) -> Option<NativeSites> {
    match agent {
        AgentSoftware::Cursor | AgentSoftware::CursorCli => Some(NativeSites {
            launch: None,
            home: Some(CURSOR_SKILLS_DIR),
            workspace: None,
        }),
        _ => None,
    }
}

/// Whether this module delivers `agent`'s launch MCP servers
/// ([`CURSOR_MCP_FILE`] at the user or the project level).
pub fn delivers_mcp_servers(agent: AgentSoftware) -> bool {
    matches!(agent, AgentSoftware::Cursor | AgentSoftware::CursorCli)
}

/// Whether `name` is usable as a skill's directory name: one ordinary path
/// component, so its file cannot land anywhere but in its own directory
/// under the skill root.
fn plain_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
        && !name.contains(['/', '\\'])
}

fn line(kind: &str, section: &str, name: &str) -> ReportLine {
    ReportLine {
        key: format!("{LAUNCH_LAYER}.{section}.{name}"),
        kind: kind.to_string(),
        name: name.to_string(),
        result: ReportResult::Unsupported,
        detail: String::new(),
        native_name: None,
        layer: LAUNCH_LAYER.to_string(),
        required: false,
    }
}

impl ConceptEmitter for LaunchSkillsAndMcp {
    fn concept(&self) -> &'static str {
        "launch skills and MCP servers"
    }

    fn plan(
        &self,
        _inputs: &AgentConfigInputs<'_>,
        target: &TargetAgent,
        delivery: &mut DeliveryPlanner<'_>,
        report: &mut LaunchReport,
    ) {
        let skills = delivery.launch().skills.clone();
        let servers = delivery.launch().mcp_servers.clone();
        if let Some(sites) = skill_sites(target.agent) {
            for skill in &skills {
                let mut item = line("skill", "skills", &skill.name);
                if !plain_name(&skill.name) {
                    item.detail = format!(
                        "the skill's name {:?} is not a plain directory name, so it has no \
                         location",
                        skill.name
                    );
                } else {
                    let relative = Path::new(&skill.name).join("SKILL.md");
                    match delivery.place(&sites, &relative, skill.content.clone().into_bytes()) {
                        Ok(placement) => {
                            item.result = ReportResult::Delivered;
                            item.native_name = Some(format!("/{}", skill.name));
                            item.detail = format!(
                                "{} ({})",
                                delivery.placement_detail(target.agent, &sites, &placement),
                                placement.path.display()
                            );
                        }
                        Err(not_placed) => item.detail = not_placed.reason(),
                    }
                }
                report.push(item);
            }
        }
        if delivers_mcp_servers(target.agent) && !servers.is_empty() {
            plan_mcp_servers(&servers, delivery, report);
        }
    }
}

/// The servers by name, a later server of a name replacing an earlier one
/// (as the launch's own merge always did), with an `ignored` line for each
/// one replaced.
fn unique_servers<'s>(
    servers: &'s [McpServerConfig],
    report: &mut LaunchReport,
) -> Vec<&'s McpServerConfig> {
    let mut kept: Vec<&McpServerConfig> = Vec::new();
    for server in servers {
        if let Some(index) = kept.iter().position(|earlier| earlier.name == server.name) {
            let mut item = line("mcp-server", "mcp-servers", &server.name);
            item.result = ReportResult::Ignored;
            item.detail =
                "replaced by a later MCP server of the same name given to the launch".to_string();
            report.push(item);
            kept.remove(index);
        }
        kept.push(server);
    }
    kept
}

/// The `{"mcpServers": {...}}` document for `servers`, keys in name order.
fn mcp_document(servers: &[&McpServerConfig]) -> Result<Value, serde_json::Error> {
    let mut entries = Map::new();
    for server in servers {
        entries.insert(
            server.name.clone(),
            serde_json::to_value(server.to_entry())?,
        );
    }
    let mut document = Map::new();
    document.insert(MCP_SERVERS_TABLE.to_string(), Value::Object(entries));
    Ok(Value::Object(document))
}

fn plan_mcp_servers(
    servers: &[McpServerConfig],
    delivery: &mut DeliveryPlanner<'_>,
    report: &mut LaunchReport,
) {
    let servers = unique_servers(servers, report);
    // Rule 2: a server whose name the managed home's file already has is
    // another session's or the user's, and is left as it is.
    // Delivery checks again, under the lock of the file's directory.
    let occupied = match &delivery.context().home {
        AgentHome::Managed(home) => occupied_servers(home, &servers),
        AgentHome::Host(_) => BTreeMap::new(),
    };
    let placed: Vec<&McpServerConfig> = servers
        .iter()
        .copied()
        .filter(|server| !occupied.contains_key(&server.name))
        .collect();
    let outcome = if placed.is_empty() {
        // Never read: every server has its `location-occupied` reason.
        Err(String::new())
    } else {
        place_mcp_servers(&placed, delivery)
    };
    for server in servers {
        let mut item = line("mcp-server", "mcp-servers", &server.name);
        match (occupied.get(&server.name), &outcome) {
            (Some(reason), _) => item.detail = reason.clone(),
            (None, Ok(detail)) => {
                item.result = ReportResult::Delivered;
                item.detail = detail.clone();
            }
            (None, Err(reason)) => item.detail = reason.clone(),
        }
        report.push(item);
    }
}

/// The servers among `servers` whose name `~/.cursor/mcp.json` of the
/// managed home `home` already has under `mcpServers`, each with its
/// `location-occupied` reason. A file that cannot be read or parsed names
/// none here: delivery then refuses it and the launch fails.
fn occupied_servers(home: &Path, servers: &[&McpServerConfig]) -> BTreeMap<String, String> {
    let path = home.join(CURSOR_MCP_FILE);
    let present = entry_names(
        home,
        &path,
        KeyedFormat::Json,
        &[MCP_SERVERS_TABLE.to_string()],
    )
    .unwrap_or_default();
    servers
        .iter()
        .filter(|server| present.contains(&server.name))
        .map(|server| {
            (
                server.name.clone(),
                format!(
                    "{LOCATION_OCCUPIED}: {} already has an MCP server named {:?}, from \
                     another session on this home or from the user, and it is left as it is",
                    path.display(),
                    server.name
                ),
            )
        })
        .collect()
}

/// Plan `servers` (none of them occupied) into the managed home's
/// `~/.cursor/mcp.json` (rule 2) or a project file of the session's own
/// (rule 3): the detail for each server's line, or why none is placed.
fn place_mcp_servers(
    servers: &[&McpServerConfig],
    delivery: &mut DeliveryPlanner<'_>,
) -> Result<String, String> {
    let document = mcp_document(servers)
        .map_err(|error| format!("the MCP servers could not be rendered as JSON: {error}"))?;
    match delivery.context().home.clone() {
        // Rule 2: each server written whole into the managed home's
        // user-level file, and taken out again at teardown while unchanged.
        AgentHome::Managed(home) => {
            let path = home.join(CURSOR_MCP_FILE);
            let keyed = KeyedFile {
                home: home.clone(),
                path: path.clone(),
                format: KeyedFormat::Json,
                values: document,
                write: true,
                merge: KeyedMerge::WholeEntries(vec![MCP_SERVERS_TABLE.to_string()]),
            };
            delivery
                .merge_into_managed_file(&home, keyed)
                .map(|()| {
                    format!(
                        "{}: written into {} under {MCP_SERVERS_TABLE} as a whole entry, taken \
                         out again at teardown while unchanged",
                        super::delivery::DeliveryRule::ManagedHome.describe(),
                        path.display()
                    )
                })
                .map_err(|not_placed| not_placed.reason())
        }
        // Rule 3: a project file of the session's own, only where none
        // exists; never a rewrite of the repository's or the user's.
        AgentHome::Host(_) => {
            let sites = NativeSites {
                launch: None,
                home: None,
                workspace: Some(".cursor"),
            };
            let mut contents = serde_json::to_vec_pretty(&document).unwrap_or_default();
            contents.push(b'\n');
            delivery
                .place(&sites, Path::new("mcp.json"), contents)
                .map(|placement| {
                    format!(
                        "{} ({}), removed at teardown",
                        placement.rule.describe(),
                        placement.path.display()
                    )
                })
                .map_err(|not_placed: NotPlaced| not_placed.reason())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skill_name_must_be_one_plain_component() {
        assert!(plain_name("review"));
        assert!(plain_name("desktop-automation"));
        for bad in ["", ".", "..", "a/b", "../x", "/abs", "a\\b"] {
            assert!(!plain_name(bad), "{bad:?} is not a plain name");
        }
    }

    #[test]
    fn only_the_cursor_launchers_get_launch_pieces_here() {
        for agent in [AgentSoftware::Cursor, AgentSoftware::CursorCli] {
            assert!(skill_sites(agent).is_some_and(|sites| sites.workspace.is_none()));
            assert!(delivers_mcp_servers(agent));
        }
        for agent in [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Antigravity,
        ] {
            assert!(skill_sites(agent).is_none());
            assert!(!delivers_mcp_servers(agent));
        }
    }
}
