// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **The project materializers a server can run, and the one a workspace
//! names** (`specs/Workspace-Repositories.md` § "Tracked branches"; campaign
//! milestone WA2b).
//!
//! A workspace names its materializer by id: its enrollment records
//! `materializer` beside the accepted source and revision
//! (`ah_local_db::AcceptedSource::materializer`), and an enrollment that names
//! none uses the built-in plain Git materializer. The workspace feed's sweep
//! and execution profile previews plan the workspace's membership through the
//! materializer it names.
//!
//! The id is only a name: the server looks it up in its **own** registry, so a
//! workspace never chooses what runs on the server. The registry holds
//!
//! - the built-in plain Git materializer, which `ah` serves itself; and
//! - the `[project-materializers.<id>]` entries of the trusted tiers of the
//!   database configuration in force for the workspace
//!   ([`ProjectMaterializerRegistry::register_from_configuration`]): an
//!   organization, team or workspace administrator registers an executable the
//!   server host provides, as for any other materializer
//!   (`specs/Configuration.md` § "`[project-materializers.<id>]` Sections").
//!
//! A workspace that names a materializer the registry does not hold, or one
//! that is registered but cannot be started, is reported with the reason and
//! never planned through another materializer: planning a Reprobuild workspace
//! with the plain Git adapter would read the wrong membership file and
//! silently follow nothing.

use ah_project_materializer::capability;
use ah_project_materializer::protocol::PROTOCOL_VERSION;
use ah_project_materializer::registry::{
    DescriptorOrigin, PLAIN_GIT_ID, ProjectMaterializerDescriptor, ProjectMaterializerRegistry,
};

/// The built-in plain Git materializer, which `ah` serves itself
/// (`ah __project-materializer plain-git`), or `None` when this server cannot
/// find its `ah` executable.
pub fn builtin_plain_git() -> Option<ProjectMaterializerDescriptor> {
    let ah = ah_core::agent_executor::ah_full_path().ok()?;
    Some(ProjectMaterializerDescriptor {
        id: PLAIN_GIT_ID.to_string(),
        argv: vec![
            ah,
            "__project-materializer".to_string(),
            PLAIN_GIT_ID.to_string(),
        ],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    })
}

/// The materializers this server may run: the built-in plain Git adapter and,
/// when `resolved` is given, the trusted entries of that configuration.
pub fn server_registry(resolved: Option<&config_core::Resolved>) -> ProjectMaterializerRegistry {
    let mut registry = ProjectMaterializerRegistry::new();
    if let Some(builtin) = builtin_plain_git() {
        registry.register_builtin(builtin);
    }
    if let Some(resolved) = resolved {
        registry.register_from_configuration(&resolved.json, &resolved.provenance);
    }
    registry
}

/// The descriptor of the materializer a workspace names (`named`; `None` is the
/// built-in plain Git one), or why this server cannot run it. The reason names
/// the materializer and the workspace's choice, so a log line or a report that
/// carries it stands alone.
pub fn select_named(
    registry: &ProjectMaterializerRegistry,
    named: Option<&str>,
) -> Result<ProjectMaterializerDescriptor, String> {
    let id = named.unwrap_or(PLAIN_GIT_ID);
    registry.select(id).cloned().map_err(|reason| {
        let how = if named.is_some() {
            "names"
        } else {
            "uses by default"
        };
        format!("the workspace {how} the materializer {id}, which this server cannot run: {reason}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(id: &str) -> ProjectMaterializerDescriptor {
        ProjectMaterializerDescriptor {
            id: id.to_string(),
            argv: vec!["/opt/materializer".to_string()],
            protocol_version: PROTOCOL_VERSION,
            config: None,
            required_capabilities: Vec::new(),
            origin: DescriptorOrigin::Configuration {
                scope: "server".to_string(),
            },
        }
    }

    #[test]
    fn a_workspace_gets_the_materializer_it_names_and_never_another() {
        let mut registry = ProjectMaterializerRegistry::new();
        registry.register_builtin(configured("reprobuild"));
        let selected = select_named(&registry, Some("reprobuild")).expect("registered");
        assert_eq!(selected.id, "reprobuild");

        // A materializer the server does not hold is an error that names it
        // and the workspace's choice, even though another one is registered.
        let error = select_named(&registry, Some("nonexistent")).expect_err("not registered");
        assert!(
            error.contains("names the materializer nonexistent") && error.contains("cannot run"),
            "{error}"
        );
        // No name means the built-in plain Git one, which this registry lacks.
        let error = select_named(&registry, None).expect_err("plain-git is not registered");
        assert!(
            error.contains("uses by default the materializer plain-git"),
            "{error}"
        );
    }
}
