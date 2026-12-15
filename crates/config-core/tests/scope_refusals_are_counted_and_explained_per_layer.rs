// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The scope refusals of a resolution, as `ah config --explain` and the
//! loader's warning report them (`config_core::provenance::ScopeRefusal`,
//! `Provenance::scope_refusal_count`): each layer's count is that layer's
//! refusals alone, and each refusal names its layer and says why that kind of
//! layer may not set a daemon-wide key, without the value.
//!
//! Spec: `specs/Configuration.md` § "Enforcement at load" (step 1, scope
//! admission: "The provenance records it as a scope refusal: the key, the
//! layer (with its loaded tier …), and the key's scope"; "each `(layer, key)`
//! pair is reported … naming the key and the layer, never the value"). No
//! mocks: the production loader over injected database and repository layers,
//! as the daemon's fragments store injects them, and a command-line layer.

mod support;

use config_core::paths::Paths;
use config_core::{InjectedLayer, Scope, load_all_with_injected};
use serde_json::json;
use support::logged;

/// Each layer's count of scope refusals covers that layer's refusals only, and each refusal names its layer and explains, without the value, why that kind of layer may not set a daemon-wide key.
///
/// `repository-fetcher.interval` and `repository-fetcher.exclude` are
/// daemon-wide (`host`) keys that admit neither a workspace, database or
/// repository layer nor the process's own input. The database workspace layer
/// sets one, the repository two, and the command line one; the user's and the
/// system's (absent) files set none.
///
/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#enforcement-at-load
#[test]
fn scope_refusals_are_counted_and_explained_per_layer() {
    logged(
        "scope_refusals_are_counted_and_explained_per_layer",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            let paths = Paths {
                system: dir.path().join("absent-system.toml"),
                user: dir.path().join("absent-user.toml"),
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let injected = [
                InjectedLayer::new(
                    Scope::DbWorkspace,
                    json!({"repository-fetcher": {"interval": "1m"}}),
                ),
                InjectedLayer::new(
                    Scope::Repo,
                    json!({"repository-fetcher": {
                        "interval": "2m",
                        "exclude": ["github.com/repo/*"]
                    }}),
                ),
            ];
            let flags = json!({"repository-fetcher": {"interval": "3m"}});
            let resolved = load_all_with_injected(&paths, Some(&flags), &injected)
                .map_err(|error| format!("did not resolve: {error:#}"))?;
            let provenance = &resolved.provenance;
            log.line(format!("scope refusals: {:?}", provenance.scope_refusals));

            // Vacuity guard: the loader refused all four values.
            ensure_eq!(
                log,
                provenance.scope_refusals.len(),
                4,
                "every daemon-wide value of those layers is refused"
            );
            for (scope, count) in [
                (Scope::DbWorkspace, 1),
                (Scope::Repo, 2),
                (Scope::Flags, 1),
                (Scope::User, 0),
                (Scope::System, 0),
                (Scope::Env, 0),
            ] {
                ensure_eq!(
                    log,
                    provenance.scope_refusal_count(scope),
                    count,
                    "the refusals counted for the {scope:?} layer"
                );
            }

            for refusal in &provenance.scope_refusals {
                let (label, layers) = match refusal.scope {
                    Scope::DbWorkspace => (
                        "db-workspace (configured)",
                        "workspace, database or repository layers",
                    ),
                    Scope::Repo => (
                        "repo (untrusted)",
                        "workspace, database or repository layers",
                    ),
                    Scope::Flags => (
                        "command-line (invoking-user)",
                        "the environment, --config or command line",
                    ),
                    other => return Err(format!("unexpected refusal from {other:?}")),
                };
                let reason = refusal.reason();
                ensure_eq!(
                    log,
                    refusal.layer_label(),
                    label,
                    "the refusal of {} names its layer and tier",
                    refusal.key
                );
                ensure!(
                    log,
                    reason.starts_with("a daemon-wide key is not read from")
                        && reason.contains(layers),
                    "the {:?} refusal of {} explains which layers may not set it: {reason:?}",
                    refusal.scope,
                    refusal.key
                );
                for value in ["1m", "2m", "3m", "github.com/repo/*"] {
                    ensure!(
                        log,
                        !reason.contains(value),
                        "the reason never quotes a value ({value:?})"
                    );
                }
            }
            Ok(())
        },
    );
}
