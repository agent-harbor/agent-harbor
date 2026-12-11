// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the behaviour tests: configuration layers through the
//! real loader, contributions with an explicit origin, a minimal inline
//! launch, and planned dependency closures.

use std::path::PathBuf;

use ah_config_types::sandbox_profiles::EffectiveConfig;
use ah_execution_profiles::catalog::ResolvedProfile;
use ah_execution_profiles::merge::{Contribution, Merged};
use ah_execution_profiles::preview::PlannedClosure;
use ah_project_materializer::protocol::{
    ClosureReason, Plan, PlannedRepository, RequiredCredential, ResolvedSource,
};
use ah_rest_api_contract::{CreateTaskRequest, DiagnosticCode, FieldDiagnostic, FieldOrigin};
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use serde_json::{Map, Value, json};

/// No configuration file of any scope: only the injected layers load.
pub fn no_files() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// The scope's configuration through the real loader.
pub fn loaded(layers: &[InjectedLayer]) -> EffectiveConfig {
    load_all_with_injected(&no_files(), None, layers)
        .expect("layers load")
        .sandbox_effective_config()
}

/// A database layer of `scope` holding `[execution-profiles]` = `profiles`.
pub fn layer(scope: Scope, profiles: Value) -> InjectedLayer {
    InjectedLayer::with_fragment(
        scope,
        json!({ "execution-profiles": profiles }),
        "execution-profiles",
    )
}

/// A configuration-layer origin of `tier` (`configured`, `invoking-user`,
/// `untrusted`).
pub fn layer_origin(scope: &str, tier: &str) -> FieldOrigin {
    FieldOrigin::Layer {
        scope: scope.to_string(),
        tier: tier.to_string(),
        source: None,
    }
}

/// `table` as a profile table.
pub fn table(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("a table")
}

/// A contribution of `table` from `origin`.
pub fn contribution(origin: FieldOrigin, value: Value) -> Contribution {
    Contribution {
        origin,
        table: table(value),
    }
}

/// A profile named `p` merged from `layers`, lowest precedence first.
pub fn profile(layers: Vec<(FieldOrigin, Value)>) -> ResolvedProfile {
    let contributions: Vec<Contribution> =
        layers.into_iter().map(|(origin, value)| contribution(origin, value)).collect();
    let mut merged = Merged::of(&contributions);
    let diagnostics = merged.take_diagnostics();
    ResolvedProfile {
        name: "p".into(),
        merged,
        diagnostics,
    }
}

/// A minimal valid inline launch, with `extra` keys merged in.
pub fn inline_request(extra: Value) -> CreateTaskRequest {
    let mut body = json!({
        "prompt": "fix the bug",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "agents": [{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }],
        "output": { "format": "text", "flavor": "native" },
    });
    for (key, value) in extra.as_object().expect("object") {
        body[key] = value.clone();
    }
    serde_json::from_value(body).expect("a valid CreateTaskRequest")
}

/// Whether `diagnostics` holds one of `code` on `field`.
pub fn has(diagnostics: &[FieldDiagnostic], field: &str, code: DiagnosticCode) -> bool {
    diagnostics.iter().any(|d| d.field == field && d.code == code)
}

/// A repository of a planned closure, added for `reasons`.
pub fn planned_repository(id: &str, reasons: Vec<ClosureReason>) -> PlannedRepository {
    PlannedRepository {
        id: id.into(),
        path: format!("repos/{id}"),
        url: format!("https://forge.example/{id}.git"),
        git_ref: None,
        commit: format!("{id}-commit"),
        depends_on: Vec::new(),
        reasons,
        credential: None,
        track: Vec::new(),
    }
}

/// A closure planned for project `app`: `repositories`, and the credentials
/// materializing them needs.
pub fn planned(
    repositories: Vec<PlannedRepository>,
    credentials: &[(&str, &[&str])],
) -> PlannedClosure {
    PlannedClosure {
        materializer: "plain-git".into(),
        plan: Plan {
            snapshot_id: "sha256:snapshot".into(),
            projects: vec!["app".into()],
            catalog: Vec::new(),
            repositories,
            build_inputs: Vec::new(),
            required_credentials: credentials
                .iter()
                .map(|(reference, repositories)| RequiredCredential {
                    reference: (*reference).into(),
                    repositories: repositories.iter().map(|r| (*r).to_string()).collect(),
                })
                .collect(),
            required_capabilities: Vec::new(),
            path_selection: None,
        },
        source: ResolvedSource {
            repository: "/srv/monorepo".into(),
            revision: "HEAD".into(),
            commit: "source-commit".into(),
        },
        isolation: "sandbox".into(),
    }
}
