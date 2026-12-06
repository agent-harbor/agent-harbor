// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sandbox a supervised launch asks the daemon's task to run its agent
//! under (Agent Session Supervision §3.2 "The CLI"; `specs/CLI/sandbox.md`
//! § Sandbox Profile Selection and Shared Flags).
//!
//! A direct launch resolves its sandbox from its flags, `AH_SANDBOX_PROFILE`
//! and the `AH_SANDBOX_*` overrides, and its configuration (`sandbox.profile`
//! and the other `[sandbox]` keys), and a profile selected by the
//! configuration or the environment applies (Sandbox Profiles SBP-M3,
//! decision A's confirmed reading, 2026-12-02). The daemon's task does not see
//! the launch's environment or necessarily its configuration, and a REST
//! task's `sandbox` can name only two outcomes the executor honours: nothing
//! (the agent's command resolves the default, `local`) or
//! `profile = "disabled"` (`--no-sandbox`); another profile name is not
//! forwarded (`specs/REST-Service/API.md`, `sandbox.profile`). So:
//!
//! - a launch that resolved `disabled` (from `--no-sandbox`, a native bypass
//!   flag, `AH_SANDBOX_PROFILE` or `sandbox.profile`) asks for
//!   `sandbox.profile = "disabled"`;
//! - a launch whose spec is exactly the default (`local` with nothing from
//!   the environment or the configuration changing it) asks for a sandbox
//!   with no settings, which the executor runs under `local`;
//! - any other spec is refused before anything is started, naming the
//!   profile and where it came from, since the daemon's task would run the
//!   agent under another sandbox than the one the launch resolved.
//!
//! The selection flags themselves never get here with a value: the launch
//! refuses them as options it cannot carry (`uncarried_option`), except
//! `--no-sandbox`, which is carried as `disabled`.

use anyhow::{Result, bail};

use crate::sandbox_selection::{
    DEFAULT_PROFILE, ResolvedSandbox, SandboxInvocation, SandboxOverrideArgs, SandboxSelectionArgs,
};

/// The REST `sandbox` of the daemon's task for a launch that resolved
/// `resolved`, with `env` the launch's environment (it says where a refused
/// selection came from).
///
/// # Errors
///
/// A resolved spec the daemon's task cannot run the agent under: a profile
/// other than `local` or `disabled`, or `local` changed by an
/// `AH_SANDBOX_*` variable or a `[sandbox]` key. Nothing has been started
/// when this is returned.
pub(super) fn task_sandbox(
    resolved: &ResolvedSandbox,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<ah_rest_api_contract::SandboxConfig>> {
    if !resolved.sandboxed() {
        return Ok(Some(ah_rest_api_contract::SandboxConfig {
            profile: Some(crate::sandbox_selection::DISABLED_PROFILE.to_string()),
            ..ah_rest_api_contract::SandboxConfig::default()
        }));
    }
    if resolved.spec == default_spec()?.spec {
        return Ok(Some(ah_rest_api_contract::SandboxConfig::default()));
    }
    let profile = resolved.spec.origin.profile.as_str();
    let variables = crate::sandbox_selection::sandbox_variables_set(env);
    let source = if variables.is_empty() {
        "from the configuration's `sandbox.profile` or `[sandbox]` keys".to_string()
    } else {
        format!("from {} or the configuration", variables.join(", "))
    };
    bail!(
        "a supervised launch cannot run its agent under sandbox profile `{profile}` as this \
         launch resolved it ({source}): the daemon's task runs an agent only under the default \
         `{DEFAULT_PROFILE}` profile, unchanged, or under `disabled`, and does not forward \
         another profile or its settings yet; nothing was started. Launch without \
         --supervised, or select `{DEFAULT_PROFILE}` or `disabled`"
    )
}

/// The spec the daemon's task runs an agent under when it asks for a sandbox
/// with no settings: the default profile resolved with no selection, no
/// override, no environment and no configuration but the built-ins.
fn default_spec() -> Result<ResolvedSandbox> {
    let selection = SandboxSelectionArgs::default();
    let overrides = SandboxOverrideArgs::default();
    Ok(crate::sandbox_selection::resolve_invocation(
        SandboxInvocation {
            selection: &selection,
            overrides: &overrides,
            extra: &[],
            extra_overrides: &[],
            default_profile: DEFAULT_PROFILE,
        },
        &ah_config_types::sandbox_profiles::EffectiveConfig::default(),
        &|_| None,
    )?)
}

#[cfg(test)]
mod tests {
    //! Nothing is mocked: the real resolver runs against the built-ins or a
    //! configuration layer the test writes, and the environment is a map the
    //! test passes, so the ambient environment cannot change a result.

    use super::*;
    use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
    use ah_config_types::sandbox_profiles::{ConfigLayerView, EffectiveConfig};
    use std::collections::BTreeMap;

    /// What `AgentLaunch::run` resolves before the supervised launch: the
    /// selection `flags`, the environment `env` and the configuration layer
    /// `layer` (the user's configuration file).
    fn resolved(
        flags: SandboxSelectionArgs,
        env: &BTreeMap<&str, &str>,
        layer: serde_json::Value,
    ) -> ResolvedSandbox {
        let config = EffectiveConfig::new(vec![ConfigLayerView {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            origin: Some("/home/u/.config/agent-harbor/config.toml".into()),
            document: layer,
        }]);
        let env = |name: &str| env.get(name).map(|value| (*value).to_string());
        crate::sandbox_selection::resolve_invocation(
            SandboxInvocation {
                selection: &flags,
                overrides: &SandboxOverrideArgs::default(),
                extra: &[],
                extra_overrides: &[],
                default_profile: DEFAULT_PROFILE,
            },
            &config,
            &env,
        )
        .expect("resolves")
    }

    fn sandbox_of(
        flags: SandboxSelectionArgs,
        env: &BTreeMap<&str, &str>,
        layer: serde_json::Value,
    ) -> Result<Option<ah_rest_api_contract::SandboxConfig>> {
        let lookup = |name: &str| env.get(name).map(|value| (*value).to_string());
        task_sandbox(&resolved(flags, env, layer), &lookup)
    }

    fn disabled() -> Option<ah_rest_api_contract::SandboxConfig> {
        Some(ah_rest_api_contract::SandboxConfig {
            profile: Some("disabled".to_string()),
            ..ah_rest_api_contract::SandboxConfig::default()
        })
    }

    /// No selection anywhere: the task asks for a sandbox with no settings,
    /// which the executor runs under `local`.
    #[test]
    fn test_session_supervision_no_selection_runs_the_daemons_task_under_local() {
        let none = BTreeMap::new();
        assert_eq!(
            sandbox_of(
                SandboxSelectionArgs::default(),
                &none,
                serde_json::json!({})
            )
            .unwrap(),
            Some(ah_rest_api_contract::SandboxConfig::default())
        );
        // Naming the default explicitly in the configuration is the same.
        assert_eq!(
            sandbox_of(
                SandboxSelectionArgs::default(),
                &none,
                serde_json::json!({ "sandbox": { "profile": "local" } })
            )
            .unwrap(),
            Some(ah_rest_api_contract::SandboxConfig::default())
        );
    }

    /// `disabled`, from the configuration, the environment or `--no-sandbox`,
    /// is carried as `sandbox.profile = "disabled"`.
    #[test]
    fn test_session_supervision_a_disabled_selection_is_carried_to_the_daemon() {
        let none = BTreeMap::new();
        let configured = serde_json::json!({ "sandbox": { "profile": "disabled" } });
        assert_eq!(
            sandbox_of(SandboxSelectionArgs::default(), &none, configured).unwrap(),
            disabled()
        );
        let env = BTreeMap::from([("AH_SANDBOX_PROFILE", "disabled")]);
        assert_eq!(
            sandbox_of(SandboxSelectionArgs::default(), &env, serde_json::json!({})).unwrap(),
            disabled()
        );
        // The explicit flag: before, it sent no `sandbox`, which the daemon
        // has run under `local` since decision B (2026-12-01).
        assert_eq!(
            sandbox_of(
                SandboxSelectionArgs::disabled(),
                &none,
                serde_json::json!({})
            )
            .unwrap(),
            disabled()
        );
    }

    /// Another profile, from the configuration or `AH_SANDBOX_PROFILE`, is
    /// refused naming it and its source; so is `local` changed by a
    /// `[sandbox]` key or an `AH_SANDBOX_*` override.
    #[test]
    fn test_session_supervision_a_profile_the_daemon_cannot_run_is_refused() {
        let none = BTreeMap::new();
        let configured = serde_json::json!({ "sandbox": { "profile": "default-tight" } });
        let why = sandbox_of(SandboxSelectionArgs::default(), &none, configured)
            .expect_err("refused")
            .to_string();
        assert!(why.contains("`default-tight`"), "{why}");
        assert!(why.contains("`sandbox.profile`"), "{why}");
        assert!(why.contains("nothing was started"), "{why}");

        let env = BTreeMap::from([("AH_SANDBOX_PROFILE", "default-tight")]);
        let why = sandbox_of(SandboxSelectionArgs::default(), &env, serde_json::json!({}))
            .expect_err("refused")
            .to_string();
        assert!(why.contains("`default-tight`"), "{why}");
        assert!(why.contains("AH_SANDBOX_PROFILE"), "{why}");

        let keyed = serde_json::json!({ "sandbox": { "limits": { "pids-max": 77 } } });
        let why = sandbox_of(SandboxSelectionArgs::default(), &none, keyed)
            .expect_err("refused")
            .to_string();
        assert!(why.contains("`local`"), "{why}");
        assert!(why.contains("`[sandbox]` keys"), "{why}");

        let env = BTreeMap::from([("AH_SANDBOX_LIMITS_PIDS_MAX", "77")]);
        let why = sandbox_of(SandboxSelectionArgs::default(), &env, serde_json::json!({}))
            .expect_err("refused")
            .to_string();
        assert!(why.contains("AH_SANDBOX_LIMITS_PIDS_MAX"), "{why}");
    }
}
