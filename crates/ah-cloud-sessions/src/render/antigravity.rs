// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Antigravity remote agents (`specs/Cloud-Environments.md` § Per-service
//! routes; `specs/3rd-Party-Agents/AntiGravity-Cloud.md`).
//!
//! * `settings/env-setup.sh`: the project's setup script, which Antigravity
//!   runs at the start of every conversation, so the on-start commands
//!   follow the restore in it;
//! * `settings/project.json`: the project settings provision writes through
//!   `agy --remote-agent` `/projects` and `/credentials`: the repositories,
//!   the environment-variable names and the network.

use std::collections::BTreeMap;

use serde_json::json;

use super::{RenderedArtifact, artifact, json_text, setting, setup_script};
use crate::access::AccessFragment;
use crate::declaration::DeclaredEnvironment;

pub(super) fn render(
    env: &DeclaredEnvironment,
    access: &AccessFragment,
) -> (String, BTreeMap<String, RenderedArtifact>) {
    let project = env
        .services
        .antigravity
        .as_ref()
        .and_then(|s| s.project.clone())
        .unwrap_or_else(|| env.name.clone());
    let mut artifacts = BTreeMap::new();
    let body = json!({
        "project": project,
        "repositories": env.repos,
        "environment_variables": env.secrets,
        "network": {
            "level": env.network.level.as_str(),
            "hosts": env.network.hosts,
        },
    });
    artifacts.insert(
        "settings/project.json".to_string(),
        artifact(json_text(&body), setting("project")),
    );
    artifacts.insert(
        "settings/env-setup.sh".to_string(),
        artifact(
            setup_script(
                env,
                access,
                &["Antigravity runs this at the start of every conversation."],
                true,
            ),
            setting("project setup script"),
        ),
    );
    (project, artifacts)
}
