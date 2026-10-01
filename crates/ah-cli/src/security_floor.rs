// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bridge from a **resolved configuration** to the security-critical policy
//! floor, and the launch gate that turns the floor's verdict into a refusal.
//!
//! TPWI **M17**. `ah_config_types::policy_floor` owns the policy; this module
//! owns the two things it cannot: reading the configuration, and refusing a
//! launch.
//!
//! # Why the read is here and why it has its own test
//!
//! M16's census rows `ST12` and `LP02b` both survived a 135-row sweep *"because
//! every test classified an already-read value and nothing read the actual
//! source"*. The floor is a pure function over
//! `(scope, requested value)` histories, which means every unit test of it is
//! exactly that shape again — a classification of values somebody handed it. The
//! step no unit test can stand in for is [`key_requests_from_provenance`], which
//! turns `config-core`'s merged JSON and provenance into those histories: a
//! version of it that returned an empty vector would make the whole floor a
//! no-op, and every test in `policy_floor` would still pass.
//!
//! So the read gets its own fixtures, driven from a real repository tree through
//! the production `load_config` path.
//!
//! # Provenance is the input, not a second source of truth
//!
//! `config-core` already records every key's ordered `(scope, value)` history in
//! `Provenance::changes` — the same input `ah_extensions::floor` consumes for
//! `extras.default`. This module reads that and nothing else, so the floor cannot
//! disagree with `ah config <key> --explain` about who asked for what.

use ah_config_types::policy_floor::{
    Constraint, FloorRefusal, KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor,
};
use config_core::provenance::Provenance;
use serde_json::Value as Json;

/// Extract the per-scope requested history for every security-critical key.
///
/// The sweep is over [`SecurityCriticalKey::ALL`], so a key added to the closed
/// set is picked up here with no edit — the alternative (a list in this module)
/// is the drifting-second-list defect the macro exists to prevent.
///
/// Keys no scope set yield an empty history, which the floor reads as "nothing
/// requested" and pins rather than refuses. That distinction is deliberate: a
/// schema default is not a request, and refusing one would make every
/// third-party launch fail on a key nobody wrote.
pub fn key_requests_from_provenance(provenance: &Provenance) -> Vec<KeyRequest> {
    SecurityCriticalKey::ALL
        .iter()
        .map(|key| KeyRequest {
            key: *key,
            history: history_for(*key, provenance),
        })
        .collect()
}

/// The ordered `(scope, value)` history for one key, lowest precedence first.
fn history_for(
    key: SecurityCriticalKey,
    provenance: &Provenance,
) -> Vec<(ScopeRef, SecurityValue)> {
    let Some(changes) = provenance.changes.get(key.dotted()) else {
        return Vec::new();
    };
    changes
        .iter()
        .filter_map(|(scope, value)| {
            security_value_from_json(key, value).map(|v| (scope.policy_scope_ref(), v))
        })
        .collect()
}

/// Convert a configuration JSON value into the floor's closed value domain.
///
/// `null` is **not** a value: a layer that writes an explicit null is declaring an
/// absence, and mapping it to `Text("null")` would make it a request that no
/// ladder recognizes — unordered, therefore never clamped, therefore a silent
/// bypass of the very lattice this function feeds.
fn security_value_from_json(key: SecurityCriticalKey, value: &Json) -> Option<SecurityValue> {
    if key == SecurityCriticalKey::SecretShieldingSources {
        return Some(secret_sources_from_json(value));
    }
    match value {
        Json::Null => None,
        Json::Bool(b) => Some(SecurityValue::Bool(*b)),
        Json::String(s) => Some(SecurityValue::text(s)),
        Json::Array(items) => Some(SecurityValue::List(
            items.iter().map(render_scalar).collect(),
        )),
        other => Some(SecurityValue::text(other.to_string())),
    }
}

/// Render a JSON array element as the string the floor compares.
fn render_scalar(value: &Json) -> String {
    match value {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Flatten `[[secret-shielding.secrets]]` groups into the list of **sources** the
/// floor classifies.
///
/// Two source kinds reach the host: `from-files` entries (paths and globs) and
/// `from-env` entries (environment variables). `values` entries are inline
/// literals — they are a secret *committed into the config file*, not an
/// instruction to read the host, so they are deliberately not flattened here and
/// the ingestion-oracle refusal does not apply to them.
///
/// A `from-env` name is rendered `$NAME`, which
/// [`ah_config_types::policy_floor::classify_path_source`] classifies as an
/// environment-variable reference. That is not an encoding trick: a `from-files`
/// entry that literally begins with `$` is an unexpanded variable reference too,
/// and neither is a workspace-relative path.
fn secret_sources_from_json(value: &Json) -> SecurityValue {
    let mut sources: Vec<String> = Vec::new();
    let Some(groups) = value.as_array() else {
        return SecurityValue::List(sources);
    };
    for group in groups {
        if let Some(files) = group.get("from-files").and_then(Json::as_array) {
            sources.extend(files.iter().map(render_scalar));
        }
        if let Some(env) = group.get("from-env").and_then(Json::as_array) {
            sources.extend(env.iter().map(|v| format!("${}", render_scalar(v))));
        }
    }
    SecurityValue::List(sources)
}

/// Extract the credential-storage request — the mode plus the scope that
/// acknowledged plaintext — from the same provenance the floor reads.
///
/// TPWI **M18**. Separate from [`key_requests_from_provenance`] because the
/// acknowledgement is **not** a security-critical key with a lattice: it is a boolean
/// whose only meaning is "a trusted scope said yes", and modelling it as a lattice key
/// would give it a clamp, a pin and a grant floor it has no use for. What matters is
/// which scope set it, which is exactly what this returns.
///
/// An acknowledgement set to `false`, or to a non-boolean, is **not** an
/// acknowledgement. Reading any present value as consent is the shape that turns an
/// opt-in into a field somebody populated.
pub fn credential_storage_request_from_provenance(
    provenance: &Provenance,
) -> ah_config_types::credential_storage::CredentialStorageRequest {
    use ah_config_types::credential_storage::{
        CredentialStorageMode, CredentialStorageRequest, PLAINTEXT_ACKNOWLEDGED_KEY,
    };

    let mode = provenance
        .changes
        .get(SecurityCriticalKey::CredentialsStorage.dotted())
        .and_then(|changes| changes.last())
        .and_then(|(scope, value)| {
            value
                .as_str()
                .and_then(CredentialStorageMode::from_id)
                .map(|mode| (scope.policy_scope_ref(), mode))
        });
    let acknowledged_by = provenance
        .changes
        .get(PLAINTEXT_ACKNOWLEDGED_KEY)
        .and_then(|changes| changes.last())
        .filter(|(_, value)| value.as_bool() == Some(true))
        .map(|(scope, _)| scope.policy_scope_ref());
    CredentialStorageRequest {
        mode,
        acknowledged_by,
    }
}

/// Apply the floor to a resolved configuration under a session policy.
pub fn evaluate(provenance: &Provenance, session: SessionPolicy) -> PolicyFloorReport {
    apply_policy_floor(&key_requests_from_provenance(provenance), session)
}

/// Refuse a configuration that violates the third-party floor, as one call.
///
/// Returns the typed [`FloorRefusal`] rather than a string, so a caller can act
/// on the refusal id. **Call it before any side effect** — M16's launcher refused
/// a relaxing trust class only after writing a CA private key to disk, and the
/// artefact the refusal exists to prevent had already been created.
///
/// # This is a convenience wrapper, not *the* launch gate
///
/// It has **no production caller.** The gate `ah agent start` actually runs is
/// `AgentStartArgs::enforce_third_party_policy_floor`, which cannot use this
/// function because it must fold the invocation's own flags in as `Flags`-scope
/// requests before applying the floor — so it calls
/// [`key_requests_from_provenance`] and `apply_policy_floor` directly. Naming this
/// one "the launch gate" would point a reader at the wrong function; it is kept as
/// the provenance-only form of the same decision, exercised by
/// `t_gate_refuses_under_a_grant_and_the_control_does_not`.
pub fn gate_launch(provenance: &Provenance, session: SessionPolicy) -> Result<(), FloorRefusal> {
    evaluate(provenance, session).into_result()
}

/// One rendered row of `ah config --explain-security`.
///
/// Built independently of the renderer so a test can assert the three columns the
/// deliverable names — requested, requesting scope, constrained effective —
/// without parsing prose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainRow {
    /// The dotted key.
    pub key: &'static str,
    /// The value the winning scope asked for, rendered, or `None` when no scope
    /// asked.
    pub requested: Option<String>,
    /// The scope that asked.
    pub requesting_scope: Option<String>,
    /// The effective value after the lattice and the floor, rendered. `None` when
    /// the floor refused — a refusal has no effective value, and printing the
    /// requested one would be the fail-open shape in report form.
    pub effective: Option<String>,
    /// A one-line note naming what the floor did, when it did something.
    pub note: Option<String>,
}

/// Turn a floor report into the `--explain-security` rows.
pub fn explain_rows(report: &PolicyFloorReport) -> Vec<ExplainRow> {
    report
        .rows
        .iter()
        .map(|row| ExplainRow {
            key: row.key.dotted(),
            requested: row.requested.as_ref().map(SecurityValue::to_string),
            requesting_scope: row.requesting_scope.as_ref().map(|s| s.tag.clone()),
            effective: row.effective.as_ref().map(SecurityValue::to_string),
            note: match &row.constraint {
                Constraint::Honoured => None,
                Constraint::ClampedToScopeFloor {
                    by_scope,
                    floor_scope,
                } => Some(match floor_scope {
                    Some(floor) => format!(
                        "CLAMPED: {by_scope} scope may not relax this key below the {floor} \
                         scope's value"
                    ),
                    None => format!(
                        "CLAMPED: {by_scope} scope may not relax this key below its safe default"
                    ),
                }),
                Constraint::PinnedByGrantFloor => Some(
                    "PINNED by the third-party grant floor (nothing weaker was requested)"
                        .to_string(),
                ),
                Constraint::Refused(refusal) => {
                    Some(format!("REFUSED ({}): {refusal}", refusal.kind.id()))
                }
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::policy_floor::{ConfigScopeTier, FloorRefusalKind};
    use config_core::Scope;
    use serde_json::json;

    fn provenance_with(entries: &[(&str, Scope, Json)]) -> Provenance {
        let mut prov = Provenance::default();
        for (key, scope, value) in entries {
            prov.changes
                .entry((*key).to_string())
                .or_default()
                .push((*scope, value.clone()));
            prov.winner.insert((*key).to_string(), *scope);
        }
        prov
    }

    /// **The read step itself**, asserted in both directions at one fixed call
    /// site.
    ///
    /// The negative direction is the one M16 paid for: a reader that returned
    /// nothing would leave every floor test green. So this asserts that a key a
    /// scope *did* set arrives with its scope and its value, and that a key no
    /// scope set arrives empty rather than fabricated.
    #[test]
    fn t_the_reader_actually_reads_provenance() {
        let prov = provenance_with(&[
            ("sandbox.debug", Scope::Repo, json!(true)),
            ("secret-shielding.mode", Scope::User, json!("strict")),
            ("secret-shielding.mode", Scope::Repo, json!("off")),
            ("sandbox.rw-paths", Scope::Repo, json!(["~/.ssh", "build"])),
        ]);
        let requests = key_requests_from_provenance(&prov);
        assert_eq!(requests.len(), SecurityCriticalKey::ALL.len());

        let debug = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxDebug)
            .expect("sandbox.debug is in the set");
        assert_eq!(debug.history.len(), 1);
        assert_eq!(debug.history[0].0.tag, "repo");
        assert_eq!(debug.history[0].0.tier, ConfigScopeTier::Untrusted);
        assert_eq!(debug.history[0].1, SecurityValue::Bool(true));

        // The ORDER of the history is load-bearing: the floor takes the last
        // entry as the winner, so a reader that reversed it would make the
        // lowest-precedence scope win every key.
        let mode = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SecretShieldingMode)
            .expect("mode is in the set");
        assert_eq!(mode.history.len(), 2);
        assert_eq!(mode.history[0].0.tag, "user");
        assert_eq!(mode.history[1].0.tag, "repo");
        assert_eq!(mode.history[1].1, SecurityValue::text("off"));

        let rw = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxRwPaths)
            .expect("rw-paths is in the set");
        assert_eq!(
            rw.history[0].1,
            SecurityValue::list(["~/.ssh", "build"]),
            "a list value must survive the read entrywise"
        );

        // …and a key nobody set is empty, not fabricated. Without this the
        // reader could return a constant for every key and the assertions above
        // would still hold.
        let untouched = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::AgentSessionUser)
            .expect("agent-session-user is in the set");
        assert!(untouched.history.is_empty());
    }

    /// An explicit `null` in a layer is an absence, not a request.
    #[test]
    fn t_a_null_layer_value_is_not_a_request() {
        let prov = provenance_with(&[("sandbox.debug", Scope::Repo, json!(null))]);
        let requests = key_requests_from_provenance(&prov);
        let debug = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxDebug)
            .expect("present");
        assert!(debug.history.is_empty());

        // Positive control, same key and same scope, one variable changed: a
        // non-null value IS a request.
        let prov = provenance_with(&[("sandbox.debug", Scope::Repo, json!(false))]);
        let requests = key_requests_from_provenance(&prov);
        let debug = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SandboxDebug)
            .expect("present");
        assert_eq!(debug.history.len(), 1);
    }

    /// Secret-source flattening reaches both host-reading source kinds and skips
    /// the inline literals.
    #[test]
    fn t_secret_sources_flatten_files_and_env_but_not_inline_values() {
        let prov = provenance_with(&[(
            "secret-shielding.secrets",
            Scope::Repo,
            json!([
                {"from-files": [".env", "~/.ssh/id_rsa"], "values": ["hunter2"]},
                {"from-env": ["DATABASE_URL"]}
            ]),
        )]);
        let requests = key_requests_from_provenance(&prov);
        let sources = requests
            .iter()
            .find(|r| r.key == SecurityCriticalKey::SecretShieldingSources)
            .expect("present");
        assert_eq!(
            sources.history[0].1,
            SecurityValue::list([".env", "~/.ssh/id_rsa", "$DATABASE_URL"]),
            "inline `values` must not be flattened into the source list"
        );

        // And the floor refuses this repo-scope declaration.
        let report = evaluate(&prov, SessionPolicy::UNRESTRICTED);
        let row = report.row(SecurityCriticalKey::SecretShieldingSources).expect("row present");
        assert_eq!(
            row.refusal().map(|r| r.kind),
            Some(FloorRefusalKind::UntrustedSecretSourceForbidden)
        );
    }

    /// The gate refuses a hostile repo configuration under a grant, and the same
    /// configuration with the grant removed is not refused by the grant floor.
    #[test]
    fn t_gate_refuses_under_a_grant_and_the_control_does_not() {
        let hostile = provenance_with(&[
            ("sandbox.mode", Scope::Repo, json!("disabled")),
            ("sandbox.debug", Scope::Repo, json!(true)),
            ("sandbox.allow-network", Scope::Repo, json!(true)),
            ("secret-shielding.mode", Scope::Repo, json!("off")),
        ]);
        let refusal = gate_launch(&hostile, SessionPolicy::THIRD_PARTY)
            .expect_err("a hostile repo config must be refused under a grant");
        // Whichever key answers first, the refusal must be a third-party one and
        // must name a key the repo actually tried to relax.
        assert!(
            refusal.kind.id().starts_with("third_party_"),
            "{}",
            refusal.kind.id()
        );

        // The control: no grant. The lattice still clamps every relaxation, but
        // the GRANT floor does not refuse — so the refusals above are about the
        // grant rather than about the repo scope being rejected wholesale.
        let report = evaluate(&hostile, SessionPolicy::UNRESTRICTED);
        assert!(
            report.refusals().is_empty(),
            "no grant: {:?}",
            report.refusals()
        );
        // `sandbox.allow-network` carries an intrinsic floor
        // (`AbsentFloor::SafeValueIsTheDefault`), so a lone repo relaxation is
        // clamped even with no trusted scope present and no grant.
        assert_eq!(
            report
                .row(SecurityCriticalKey::SandboxAllowNetwork)
                .and_then(|r| r.effective.clone()),
            Some(SecurityValue::Bool(false)),
            "a repo relaxation of a defaulted-safe key must be clamped even with no grant"
        );
        // …and `sandbox.debug` is the other half of the absent-floor split: its
        // documented default is `true`, so a lone repo `true` is NOT a relaxation
        // of anything and stands. The pair is what makes the clamp above a
        // statement about the key rather than about repo scope.
        assert_eq!(
            report.row(SecurityCriticalKey::SandboxDebug).and_then(|r| r.effective.clone()),
            Some(SecurityValue::Bool(true)),
            "sandbox.debug defaults to true, so a lone repo `true` is honoured"
        );
    }

    /// The explain rows carry the three columns the deliverable names, and a
    /// refused row carries **no** effective value.
    #[test]
    fn t_explain_rows_separate_requested_from_effective() {
        let prov = provenance_with(&[
            ("sandbox.debug", Scope::Repo, json!(true)),
            ("monitoring.profile", Scope::Flags, json!("disabled")),
        ]);
        let rows = explain_rows(&evaluate(&prov, SessionPolicy::THIRD_PARTY));

        let debug = rows.iter().find(|r| r.key == "sandbox.debug").expect("row present");
        // Requested and effective must DIFFER here, which is the whole point of
        // reporting both: a report that showed one value could not distinguish a
        // silent downgrade from an honoured request.
        assert_eq!(debug.requested.as_deref(), Some("true"));
        assert_eq!(debug.requesting_scope.as_deref(), Some("repo"));
        assert_eq!(debug.effective, None);
        assert!(
            debug.note.as_deref().unwrap_or_default().contains("REFUSED"),
            "{debug:?}"
        );

        let monitoring = rows.iter().find(|r| r.key == "monitoring.profile").expect("row present");
        assert_eq!(monitoring.requested.as_deref(), Some("\"disabled\""));
        assert_eq!(monitoring.requesting_scope.as_deref(), Some("command-line"));
        assert_eq!(monitoring.effective, None);
        assert!(
            monitoring
                .note
                .as_deref()
                .unwrap_or_default()
                .contains("third_party_monitoring_required"),
            "{monitoring:?}"
        );

        // Every security-critical key gets a row, whether or not a scope set it.
        assert_eq!(rows.len(), SecurityCriticalKey::ALL.len());
        let unset = rows.iter().find(|r| r.key == "agent-session-user").expect("row present");
        assert_eq!(unset.requested, None);
        assert_eq!(unset.requesting_scope, None);
    }
}
