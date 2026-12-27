// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capability a launch records and recovery re-resolves
//! (`specs/Agent-Session-Supervision.md` §3, §6, SS-7 and SS-8).
//!
//! At admission a production launch adapter probes the binary or backend it
//! will run (`ah_agents::recovery_probe`), and [`admission_capability`]
//! turns the registry's decision into the values the obligation records:
//!
//! - `capability_revision`: the revision id of the selected entry, or of the
//!   classified entry when selection was refused;
//! - `agent_version_constraint`: `=<version>`, the exact probed version, when
//!   selection succeeded; otherwise the version the request asked for;
//! - the capsule's [`CAPABILITY_SELECTION_SETTING`] policy setting:
//!   `selected` or `refused:<refusal>`; and
//! - the capsule's [`AGENT_EXECUTABLE_SETTING`] policy setting: the
//!   `sha256:` digest of the agent executable the probe resolved, whenever
//!   the probe read one. The capsule's own `executable_identity` names the
//!   Agent Harbor runtime that starts the agent, which the launch attests;
//! - the capsule's [`AGENT_EXECUTABLE_PATH_SETTING`] policy setting: the
//!   canonical path of that executable, when the adapter could read it and
//!   its digest is the probed one ([`AdmissionCapability::with_agent_executable_path`]).
//!   With the digest it is the "recorded agent executable" of
//!   `specs/Live-Upgrades.md` § Which Binaries a Restart Uses, which a
//!   relaunch runs ([`crate::continuation_launch`]).
//!
//! At recovery, [`recovery_capability`] re-resolves what an obligation
//! recorded against the current registry and a fresh probe: a record whose
//! admission refused the selection is refused, the recorded revision must be
//! current or migrate by an explicit pair
//! ([`ah_recovery_capability::COMPATIBLE_MIGRATIONS`]), and the probe must
//! select the current entry.

use ah_domain_types::AgentSoftware;
use ah_local_db::SessionObligation;
use ah_recovery_capability::{
    Backend, CompatibleMigration, DiscoveryMethod, IdFormat, ProbeOutcome, RecoverySelection,
    Refusal, Registry, registry,
};

/// The integration kind a native CLI launch records.
pub const NATIVE_CLI_INTEGRATION: &str = "native-cli";
/// The integration kind an ACP client launch records.
pub const ACP_CLIENT_INTEGRATION: &str = "acp-client";
/// The capsule policy setting that records the admission's selection.
pub const CAPABILITY_SELECTION_SETTING: &str = "capabilitySelection";
/// The capsule policy setting that records the probed agent executable.
pub const AGENT_EXECUTABLE_SETTING: &str = "agentExecutableDigest";
/// The capsule policy setting that records the canonical path of the probed
/// agent executable (`specs/Live-Upgrades.md` § Which Binaries a Restart Uses,
/// "Recorded agent executable").
pub const AGENT_EXECUTABLE_PATH_SETTING: &str = "agentExecutablePath";
/// The [`CAPABILITY_SELECTION_SETTING`] value of a selected launch; a
/// refused one records `refused:<refusal>`.
pub(crate) const SELECTED: &str = "selected";

/// The integration kind a launch through `backend` records: the two kinds
/// launches have always recorded for the native CLI and the ACP client, and
/// the backend's own name for the others.
pub fn integration_kind(backend: Backend) -> &'static str {
    match backend {
        Backend::NativeCli => NATIVE_CLI_INTEGRATION,
        Backend::AcpAdapter => ACP_CLIENT_INTEGRATION,
        other => other.as_str(),
    }
}

/// The backend a recorded integration kind names ([`integration_kind`]
/// inverted).
pub fn integration_backend(kind: &str) -> Result<Backend, Refusal> {
    Backend::ALL
        .into_iter()
        .find(|backend| integration_kind(*backend) == kind)
        .ok_or_else(|| Refusal::UnknownIntegrationKind {
            kind: kind.to_string(),
        })
}

/// What a launch records about its capability, decided from its probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionCapability {
    /// The obligation's `capability_revision`.
    pub capability_revision: String,
    /// The obligation's `agent_version_constraint`.
    pub agent_version_constraint: String,
    /// The [`CAPABILITY_SELECTION_SETTING`] value.
    pub selection: String,
    /// The [`AGENT_EXECUTABLE_SETTING`] value, when the probe read one.
    pub agent_executable_digest: Option<String>,
    /// The [`AGENT_EXECUTABLE_PATH_SETTING`] value: the canonical path of the
    /// executable whose digest is [`Self::agent_executable_digest`].
    pub agent_executable_path: Option<String>,
    /// Why selection was refused, when it was.
    pub refusal: Option<Refusal>,
    /// The launch option with which the selected entry lets AH fix the
    /// agent's native session id (`DiscoveryMethod::FixedAtLaunch`, section
    /// 6; Claude Code's `--session-id`), when the entry declares one and the
    /// id it accepts is a UUID AH can choose. `None` when selection was
    /// refused: no entry was selected, so no entry's option applies (SS-17).
    pub fixed_session_id_option: Option<String>,
}

/// A native session id the launch fixes itself (SS-17): `id`, a fresh UUID
/// the daemon chose, passed to the agent as `option id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedNativeSessionId {
    /// The entry's fixed-id launch option (`--session-id`).
    pub option: String,
    /// The chosen id, a hyphenated lowercase UUID.
    pub id: String,
}

impl FixedNativeSessionId {
    /// The agent arguments that pass the id: `[option, id]`.
    pub fn agent_arguments(&self) -> [String; 2] {
        [self.option.clone(), self.id.clone()]
    }
}

impl AdmissionCapability {
    /// The policy settings this decision adds to a launch capsule.
    pub fn policy_settings(&self) -> Vec<(String, String)> {
        let mut settings = vec![(
            CAPABILITY_SELECTION_SETTING.to_string(),
            self.selection.clone(),
        )];
        if let Some(digest) = &self.agent_executable_digest {
            settings.push((AGENT_EXECUTABLE_SETTING.to_string(), digest.clone()));
        }
        if let Some(path) = &self.agent_executable_path {
            settings.push((AGENT_EXECUTABLE_PATH_SETTING.to_string(), path.clone()));
        }
        settings
    }

    /// A fresh native session id for this launch to fix and record before
    /// its spawn (SS-17, "Chosen by the daemon"), with the option that
    /// passes it; `None` when the selected entry declares no fixed-id launch
    /// option, or nothing was selected. Each call chooses a new id: a launch
    /// calls it once and records the result before anything uses it.
    pub fn choose_native_session_id(&self) -> Option<FixedNativeSessionId> {
        self.fixed_session_id_option.as_ref().map(|option| FixedNativeSessionId {
            option: option.clone(),
            id: uuid::Uuid::new_v4().hyphenated().to_string(),
        })
    }

    /// Record `path` as the agent executable the probe read, when
    /// `path_digest` (the digest of the file at `path`, read by the caller
    /// after the probe) is the probed digest. A file replaced between the
    /// probe and that read is not the probed executable, and no path is
    /// recorded for it: the capsule never pairs a digest with a path that
    /// names other bytes.
    pub fn with_agent_executable_path(mut self, path: &str, path_digest: &str) -> Self {
        if self.agent_executable_digest.as_deref() == Some(path_digest) && !path.is_empty() {
            self.agent_executable_path = Some(path.to_string());
        }
        self
    }
}

/// The fixed-id launch option `entry` declares, when the id it accepts is a
/// UUID (the only format a daemon can choose an id in without the vendor's
/// own rules; every entry with such an option today takes one).
fn fixed_session_id_option(entry: &ah_recovery_capability::RecoveryCapability) -> Option<String> {
    match (&entry.identity.discovery, &entry.identity.format) {
        (DiscoveryMethod::FixedAtLaunch { flag }, IdFormat::Uuid) => Some(flag.clone()),
        _ => None,
    }
}

/// Decide what a launch of `software` through `backend` records, from the
/// outcome of its probe (`Err` when the probe was refused before it ran:
/// [`Registry::probe_plan`]). `requested_version` is the version the request
/// asked for, recorded when nothing was selected.
///
/// A pair the registry does not classify is an error: no launch records a
/// default capability. A refused selection is returned as data, so the
/// caller decides whether the launch proceeds (see the launch adapter).
pub fn admission_capability(
    software: AgentSoftware,
    backend: Backend,
    probe: Result<&ProbeOutcome, &Refusal>,
    requested_version: &str,
) -> Result<AdmissionCapability, Refusal> {
    let registry = registry();
    let classified = registry.classification(software, backend)?;
    let selected = match probe {
        Ok(outcome) => registry.select_software(software, backend, outcome),
        Err(refusal) => Err(refusal.clone()),
    };
    let probed_digest = match probe {
        Ok(ProbeOutcome::Succeeded {
            executable_digest, ..
        }) if ah_recovery_capability::is_sha256_address(executable_digest) => {
            Some(executable_digest.clone())
        }
        _ => None,
    };
    Ok(match selected {
        Ok(selection) => AdmissionCapability {
            capability_revision: selection.revision_id,
            agent_version_constraint: format!("={}", selection.version),
            selection: SELECTED.to_string(),
            agent_executable_digest: Some(selection.executable_digest),
            agent_executable_path: None,
            refusal: None,
            fixed_session_id_option: fixed_session_id_option(selection.capability),
        },
        Err(refusal) => AdmissionCapability {
            capability_revision: classified.revision_id(),
            agent_version_constraint: requested_version.to_string(),
            selection: format!("refused:{}", refusal_tag(&refusal)),
            agent_executable_digest: probed_digest,
            agent_executable_path: None,
            refusal: Some(refusal),
            fixed_session_id_option: None,
        },
    })
}

/// The wire tag of a refusal (`version_outside_range`).
pub fn refusal_tag(refusal: &Refusal) -> String {
    serde_json::to_value(refusal)
        .ok()
        .and_then(|value| value.get("refusal").and_then(|tag| tag.as_str()).map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

/// Re-resolve the capability `obligation` recorded, against the process
/// registry and [`ah_recovery_capability::COMPATIBLE_MIGRATIONS`], for a
/// fresh `probe` of the binary or backend recovery would run.
pub fn recovery_capability<'a>(
    obligation: &SessionObligation,
    probe: &ProbeOutcome,
) -> Result<RecoverySelection<'a>, Refusal> {
    recovery_capability_in(
        registry(),
        ah_recovery_capability::COMPATIBLE_MIGRATIONS,
        obligation,
        probe,
    )
}

/// [`recovery_capability`] against an explicit registry and migration table.
pub fn recovery_capability_in<'a>(
    registry: &'a Registry,
    migrations: &[CompatibleMigration<'_>],
    obligation: &SessionObligation,
    probe: &ProbeOutcome,
) -> Result<RecoverySelection<'a>, Refusal> {
    let missing = |field: &str| Refusal::RecordIncomplete {
        field: field.to_string(),
    };
    let software = obligation.agent_software.ok_or_else(|| missing("agent_software"))?;
    let kind = obligation
        .integration_kind
        .as_deref()
        .ok_or_else(|| missing("integration_kind"))?;
    let recorded = obligation
        .capability_revision
        .as_deref()
        .ok_or_else(|| missing("capability_revision"))?;
    // A launch whose admission refused the selection was never promised
    // supervision; a later probe that happens to select must not promise it
    // (SS-7, SS-8). A record with no selection setting predates the probe
    // (it recorded the classified revision unprobed) and is re-resolved like
    // a selected one.
    if let Some(selection) = obligation
        .launch_capsule
        .as_ref()
        .and_then(|capsule| capsule.policy_settings.get(CAPABILITY_SELECTION_SETTING))
        .filter(|selection| selection.as_str() != SELECTED)
    {
        return Err(Refusal::SelectionRefusedAtAdmission {
            selection: selection.clone(),
        });
    }
    registry.select_for_recovery(
        software,
        integration_backend(kind)?,
        recorded,
        probe,
        migrations,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn probe(version: &str) -> ProbeOutcome {
        ProbeOutcome::Succeeded {
            version_output: format!("{version} (Claude Code)"),
            executable_digest: DIGEST.to_string(),
        }
    }

    #[test]
    fn a_selected_launch_records_the_exact_version_and_executable() {
        let decided = admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe("2.1.312")),
            "latest",
        )
        .expect("claude is classified");
        let entry = registry()
            .classification(AgentSoftware::Claude, Backend::NativeCli)
            .expect("claude entry");
        assert_eq!(decided.capability_revision, entry.revision_id());
        assert_eq!(decided.agent_version_constraint, "=2.1.312");
        assert_eq!(decided.selection, "selected");
        assert_eq!(decided.agent_executable_digest.as_deref(), Some(DIGEST));
        assert!(decided.refusal.is_none());
    }

    #[test]
    fn a_selected_entry_with_a_fixed_id_option_chooses_a_fresh_uuid() {
        let decided = admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe("2.1.312")),
            "latest",
        )
        .expect("claude is classified");
        assert_eq!(
            decided.fixed_session_id_option.as_deref(),
            Some("--session-id")
        );
        let first = decided.choose_native_session_id().expect("claude fixes its id");
        let second = decided.choose_native_session_id().expect("claude fixes its id");
        assert_eq!(first.option, "--session-id");
        let parsed = uuid::Uuid::parse_str(&first.id).expect("a UUID");
        assert_eq!(
            parsed.hyphenated().to_string(),
            first.id,
            "canonical spelling"
        );
        assert_ne!(first.id, second.id, "each launch chooses its own id");
        assert_eq!(
            first.agent_arguments(),
            ["--session-id".to_string(), first.id.clone()]
        );

        // Nothing selected, nothing fixed: a refused selection names no entry.
        let refused = admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe("2.1.313")),
            "latest",
        )
        .expect("claude is classified");
        assert!(refused.fixed_session_id_option.is_none());
        assert!(refused.choose_native_session_id().is_none());
    }

    #[test]
    fn a_refused_selection_is_recorded_as_refused() {
        let decided = admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe("2.1.313")),
            "latest",
        )
        .expect("claude is classified");
        assert_eq!(decided.selection, "refused:version_outside_range");
        assert_eq!(decided.agent_version_constraint, "latest");
        assert_eq!(decided.agent_executable_digest.as_deref(), Some(DIGEST));
        let unplanned = registry()
            .probe_plan(AgentSoftware::Acp, Backend::AcpAdapter)
            .expect_err("the ACP client entry has no tested range");
        let decided =
            admission_capability(AgentSoftware::Acp, Backend::AcpAdapter, Err(&unplanned), "")
                .expect("ACP is classified");
        assert_eq!(decided.selection, "refused:no_tested_version_range");
        assert!(decided.agent_executable_digest.is_none());
        assert!(
            admission_capability(
                AgentSoftware::Claude,
                Backend::Cloud,
                Ok(&probe("1.0.0")),
                ""
            )
            .is_err(),
            "an unclassified pair records nothing"
        );
    }

    #[test]
    fn integration_kinds_round_trip_and_unknown_kinds_refuse() {
        for backend in Backend::ALL {
            assert_eq!(integration_backend(integration_kind(backend)), Ok(backend));
        }
        assert_eq!(integration_kind(Backend::NativeCli), "native-cli");
        assert_eq!(integration_kind(Backend::AcpAdapter), "acp-client");
        assert!(matches!(
            integration_backend("native_cli"),
            Err(Refusal::UnknownIntegrationKind { .. })
        ));
    }
}
