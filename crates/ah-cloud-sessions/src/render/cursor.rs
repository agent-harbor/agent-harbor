// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor cloud agents and Grok Build (`specs/Cloud-Environments.md` §
//! Per-service routes; `specs/3rd-Party-Agents/Cursor-Cloud.md`).
//!
//! * `.cursor/environment.json` (committed): `install` runs the setup
//!   script, `start` the on-start commands; the same JSON is the
//!   `environmentJson` of the Environments API;
//! * `.cursor/ah-setup.sh` (committed): the setup script. The credential is
//!   a dashboard secret, so the script holds only its name.

use std::collections::BTreeMap;

use serde_json::json;

use super::{
    Destination, RenderedArtifact, artifact, default_service_name, json_text, setup_script,
};
use crate::access::AccessFragment;
use crate::declaration::DeclaredEnvironment;

const SETUP_PATH: &str = ".cursor/ah-setup.sh";

pub(super) fn render(
    env: &DeclaredEnvironment,
    access: &AccessFragment,
) -> (String, BTreeMap<String, RenderedArtifact>) {
    let settings = env.services.cursor.as_ref();
    let name = default_service_name(env, settings.and_then(|s| s.name.as_ref()));
    let mut artifacts = BTreeMap::new();

    let mut body = json!({ "install": format!("bash {SETUP_PATH}") });
    if !env.on_start.is_empty() {
        body["start"] = json!(env.on_start.join(" && "));
    }
    artifacts.insert(
        ".cursor/environment.json".to_string(),
        artifact(json_text(&body), Destination::Commit),
    );
    artifacts.insert(
        SETUP_PATH.to_string(),
        artifact(setup_script(env, access, &[], false), Destination::Commit),
    );
    (name, artifacts)
}
