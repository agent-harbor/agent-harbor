// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex cloud (`specs/Cloud-Environments.md` § Per-service routes;
//! `specs/Browser-Automation/Codex.md` § Environment operations).
//!
//! * `settings/environment-config.json`: the settings of
//!   `POST /v1/environment-configs`, in `ah-codex-cloud`'s
//!   `EnvironmentSettings` shape, except that `repositories` lists
//!   `owner/name` slugs, which apply resolves to `github-<id>`;
//! * `settings/install-script.sh`: the install script. Codex has no
//!   per-session hook, so the on-start commands follow the restore. (Codex
//!   runs the script only in the web app's onboarding thread; how a bundle
//!   reaches an API-made environment is a CENV-M0 probe.)

use std::collections::BTreeMap;

use serde_json::json;

use super::{RenderedArtifact, artifact, default_service_name, json_text, setting, setup_script};
use crate::access::AccessFragment;
use crate::declaration::{DeclaredEnvironment, NetworkLevel};

pub(super) fn render(
    env: &DeclaredEnvironment,
    access: &AccessFragment,
) -> (String, BTreeMap<String, RenderedArtifact>) {
    let settings = env.services.codex.as_ref();
    let name = default_service_name(env, settings.and_then(|s| s.name.as_ref()));
    let mut artifacts = BTreeMap::new();

    let network_policy = match env.network.level {
        NetworkLevel::None => json!({ "type": "disabled" }),
        NetworkLevel::Full => json!({ "type": "unrestricted" }),
        NetworkLevel::Limited => json!({
            "type": "restricted",
            // Codex's preset for the package registries (CODEX-M1 notes),
            // which `limited` includes.
            "presets": ["package_managers"],
            "egress_rules": env
                .network
                .hosts
                .iter()
                .map(|h| json!({ "host": h }))
                .collect::<Vec<_>>(),
        }),
    };
    let body = json!({
        "name": name,
        "repositories": env.repos,
        "network_policy": network_policy,
        "share_settings": "private",
    });
    artifacts.insert(
        "settings/environment-config.json".to_string(),
        artifact(json_text(&body), setting("environment configuration")),
    );
    artifacts.insert(
        "settings/install-script.sh".to_string(),
        artifact(
            setup_script(
                env,
                access,
                &["Codex has no per-session hook: on-start runs after the restore."],
                true,
            ),
            setting("install script"),
        ),
    );
    (name, artifacts)
}
