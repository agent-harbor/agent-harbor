// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Building a session's shielding components from its launch flags.
//!
//! `llm-api-proxy raw-tls-mitm-launch` is the session's LLM proxy: its
//! `--secret-shield-*` flags configure Outbound Secret Shielding
//! (`specs/Outbound-Secret-Shielding.md`), and its `--shield-department-pattern`
//! flags carry the union of the session's connectors' `shield_patterns`
//! (`specs/Department-SaaS-Connectors.md` § Outbound Secret Shielding for
//! Department Data, decision E of Department SaaS Connectors M7). This module
//! turns those flags into the request-path runtime and, for a trusted-local
//! session only, the response-path rehydrator, both over **one** shared
//! value↔placeholder map.
//!
//! It lives in the library rather than in the binary so the department
//! integration test can build a `third_party_no_store` session's components
//! with the same function the launcher uses: that class cannot be launched by
//! `raw-tls-mitm-launch` without the out-of-uid credential broker, and what the
//! test checks (no rehydrator exists for it) is decided here.

use std::sync::Arc;

use ah_active_proxy::shield::ShieldPattern;
use ah_config_types::secret_shielding::{SecretShieldMode, SecretShieldingConfig, SecretSource};
use ah_config_types::session_trust::SessionTrustClass;

use crate::request_shield::RequestShieldRuntime;
use crate::response_rehydrate::ResponseRehydrator;
use crate::secret_shielding::ResolvedSecrets;

/// The shielding half of a launch's flags, as `raw-tls-mitm-launch` parsed
/// them.
#[derive(Debug, Clone, Default)]
pub struct ShieldingLaunch {
    /// `off` | `on` | `strict`; `None` or an unrecognized spelling is `off`.
    pub mode: Option<String>,
    /// `--shield-secret` values.
    pub secrets: Vec<String>,
    /// `--shield-from` paths and globs.
    pub from: Vec<String>,
    /// `--shield-env` variable names.
    pub env: Vec<String>,
    /// `--shield-patterns`: the pattern/entropy backstop for undeclared secrets.
    pub patterns: bool,
    /// `--shield-department-pattern`: the session's connectors' department
    /// patterns, already resolved in the registry (an unknown name is refused
    /// before this is built).
    pub department_patterns: Vec<ShieldPattern>,
}

impl ShieldingLaunch {
    /// The session's effective mode. Department patterns raise it to
    /// `strict`: a session carrying connector data blocks what it cannot fully
    /// scan (a body that is not JSON, or too large or too deep to walk), because
    /// a department pattern that silently does not run is worse than none.
    pub fn effective_mode(&self) -> SecretShieldMode {
        if !self.department_patterns.is_empty() {
            return SecretShieldMode::Strict;
        }
        match self.mode.as_deref() {
            Some("on") => SecretShieldMode::On,
            Some("strict") => SecretShieldMode::Strict,
            _ => SecretShieldMode::Off,
        }
    }
}

/// The active shielding components for a session: a request-path runtime
/// (known-value tokenizer, backstop, department patterns, strict gate) and,
/// **only for a trusted-local session**, a response-path rehydrator built from
/// the SAME shared value↔placeholder map, so a placeholder minted on the
/// request reverses exactly on the response.
pub struct ShieldingComponents {
    /// The request-path runtime.
    pub request_shield_runtime: Arc<RequestShieldRuntime>,
    /// The session's telemetry scanner over the same known values, so an
    /// exported span carries the placeholder the provider saw
    /// (`specs/OpenTelemetry-Observability-Export.md` § "Structural Rules").
    pub telemetry_shield: ah_otel::TelemetryShield,
    /// `None` for a `third_party_no_store` session. Not "disabled": TPWI M16
    /// deliverable 2 requires the reversible un-shield to be structurally
    /// unavailable, and [`ResponseRehydrator::for_trusted_local`] takes a
    /// witness such a session cannot obtain — so this is `None` because there
    /// was nothing to construct.
    pub response_rehydrator: Option<Arc<ResponseRehydrator>>,
}

/// Build the shielding components from the launch flags. Returns `None` when
/// shielding is disabled (mode `off`/unset and no department pattern), or when
/// `on` mode resolves no known values and the pattern backstop is off (nothing
/// to do). In `strict` mode, whenever the backstop is enabled, and whenever a
/// department pattern is configured, the runtime is built even with no known
/// values so the strict fail-closed gate, the backstop and the department
/// detectors still run.
pub fn build_shielding_components(
    launch: &ShieldingLaunch,
    trust_class: &SessionTrustClass,
) -> Option<ShieldingComponents> {
    let mode = launch.effective_mode();
    if mode == SecretShieldMode::Off {
        return None;
    }

    let config = SecretShieldingConfig {
        mode: Some(mode),
        patterns: Some(launch.patterns),
        secrets: vec![SecretSource {
            from_files: launch.from.clone(),
            from_env: launch.env.clone(),
            values: launch.secrets.clone(),
            min_length: None,
        }],
    };

    // Resolve known values and pre-assign each a stable placeholder in a single
    // shared PlaceholderMap. Both the request runtime and the response
    // rehydrator are derived from this same ResolvedSecrets, so the maps are
    // identical and reversible.
    let resolved = ResolvedSecrets::resolve(&config);
    if resolved.known_values().is_empty() && mode != SecretShieldMode::Strict && !launch.patterns {
        // `on` mode with nothing to shield and no backstop: nothing to do.
        tracing::info!(
            mode = ?resolved.mode(),
            "secret-shielding: mode active but no known values, no backstop; transform inactive"
        );
        return None;
    }

    let request_shield_runtime = Arc::new(
        RequestShieldRuntime::from_resolved(&resolved)
            .with_department_patterns(launch.department_patterns.clone()),
    );
    // The response rehydrator references the SAME live shared map the request
    // runtime mints into, so backstop-minted and department-minted placeholders
    // are rehydrated on the response path too — not just the pre-assigned known
    // ones.
    //
    // TPWI M16 deliverable 2: for a `third_party_no_store` session there is no
    // rehydrator, because `trusted_local()` yields no witness to construct one
    // with. The request path still shields; only the reversal is absent.
    let response_rehydrator = trust_class.trusted_local().map(|witness| {
        Arc::new(ResponseRehydrator::for_trusted_local(
            witness,
            request_shield_runtime.shared_map(),
        ))
    });
    tracing::info!(
        mode = ?resolved.mode(),
        secrets = resolved.known_values().len(),
        patterns = resolved.patterns_enabled(),
        department_patterns = ?launch
            .department_patterns
            .iter()
            .map(|pattern| pattern.name())
            .collect::<Vec<_>>(),
        trust_class = %trust_class,
        un_shield_available = response_rehydrator.is_some(),
        "secret-shielding: request runtime active"
    );
    Some(ShieldingComponents {
        request_shield_runtime,
        response_rehydrator,
        telemetry_shield: crate::secret_shielding::telemetry_shield(Some(&resolved)),
    })
}
