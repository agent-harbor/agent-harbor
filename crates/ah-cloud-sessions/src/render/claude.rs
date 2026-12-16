// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code cloud (`specs/Cloud-Environments.md` § Per-service routes;
//! `specs/3rd-Party-Agents/Claude-Code-Web.md`).
//!
//! * `settings/environment.json`: the body of
//!   `POST /v1/environment_providers/cloud/create` without `init_script`
//!   (whether the call takes a non-null one is a CENV-M0 probe);
//! * `settings/setup.sh`: the environment's Setup script. Claude Code has no
//!   secret store a setup script can read, so provision writes the
//!   credential's assignment above the script's first command (CPAF § Token
//!   delivery per service); the rendered text holds only its name;
//! * `settings/session-start.sh`: the SessionStart hook's body, when the
//!   environment declares on-start commands.

use std::collections::BTreeMap;

use serde_json::json;

use super::{
    RenderedArtifact, artifact, default_service_name, json_text, on_start_script, setting,
    setup_script,
};
use crate::access::AccessFragment;
use crate::declaration::{DeclaredEnvironment, NetworkLevel};

pub(super) fn render(
    env: &DeclaredEnvironment,
    access: &AccessFragment,
) -> (String, BTreeMap<String, RenderedArtifact>) {
    let settings = env.services.claude.as_ref();
    let name = default_service_name(env, settings.and_then(|s| s.name.as_ref()));
    let mut artifacts = BTreeMap::new();

    let allowed_hosts: Vec<&str> = match env.network.level {
        NetworkLevel::Limited => env.network.hosts.iter().map(String::as_str).collect(),
        NetworkLevel::None | NetworkLevel::Full => Vec::new(),
    };
    let body = json!({
        "name": name,
        "kind": "anthropic_cloud",
        "config": {
            "network_config": {
                "access": env.network.level.as_str(),
                "allowed_hosts": allowed_hosts,
            },
        },
    });
    artifacts.insert(
        "settings/environment.json".to_string(),
        artifact(json_text(&body), setting("environment")),
    );

    let credential_note = access.secret.as_ref().map(|secret| {
        format!(
            "provision writes {secret}'s value above `set -euo pipefail`; it is never committed."
        )
    });
    let preamble: Vec<&str> = credential_note.iter().map(String::as_str).collect();
    artifacts.insert(
        "settings/setup.sh".to_string(),
        artifact(
            setup_script(env, access, &preamble, false),
            setting("setup script"),
        ),
    );

    if let Some(hook) = on_start_script(env) {
        artifacts.insert(
            "settings/session-start.sh".to_string(),
            artifact(hook, setting("SessionStart hook")),
        );
    }
    (name, artifacts)
}
