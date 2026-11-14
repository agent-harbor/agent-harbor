// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure construction of immutable managed-launch intent.
//!
//! This module deliberately performs no database, environment, filesystem, or
//! network reads. Production adapters must collect stable request/config input
//! before the first allocation and then pass it here so retries derive the same
//! capsule revision and effect identities.

use std::collections::BTreeMap;

use ah_domain_types::{
    AgentSoftware, AhrImportMode, DesiredProgress, ObservedExecution, SessionObligationState,
};
use ah_local_db::{
    ActivationPayloadIdentity, NativeSessionIdentities, NewSessionObligation,
    RedactedLaunchCapsule, RuntimePayloadClassification,
};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Capsule policy setting that records whether the launch allocates its own
/// workspace and whether the capsule's working directory is already that
/// workspace (`specs/Agent-Session-Supervision.md` section 3.1, rule 7).
pub const WORKSPACE_BINDING_SETTING: &str = "workspaceBinding";
/// Capsule policy setting naming the branch (ownership root) of a workspace the
/// launch allocates; the obligation's `branch_id` carries the same value.
pub const WORKSPACE_BRANCH_SETTING: &str = "workspaceBranchId";
/// [`WORKSPACE_BINDING_SETTING`] value of a capsule committed before the
/// workspace exists: its working directory is the directory the workspace is
/// derived from, not a directory a process may be launched in.
pub const WORKSPACE_PROVISIONAL: &str = "provisional";
/// [`WORKSPACE_BINDING_SETTING`] value of a capsule whose working directory is
/// the realized workspace of [`WORKSPACE_BRANCH_SETTING`].
pub const WORKSPACE_BOUND: &str = "bound";

/// Stable policy inputs whose independent digests are persisted in a capsule.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalLaunchPolicyInputs {
    pub sandbox: Value,
    pub approval: Value,
    pub tools: Value,
    pub network: Value,
    pub filesystem: Value,
    pub secrets: Value,
    pub resources: Value,
}

/// Complete secret-free request used to derive one immutable launch capsule.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalLaunchIntent {
    pub session_id: String,
    pub task_id: Option<String>,
    pub branch_id: Option<String>,
    pub owner_id: Option<String>,
    pub launch_surface_id: String,
    pub agent_software: AgentSoftware,
    pub integration_kind: String,
    pub agent_version_constraint: String,
    pub capability_revision: String,
    pub executable_identity: String,
    pub working_directory: String,
    pub arguments: Vec<String>,
    pub policy_settings: BTreeMap<String, String>,
    pub environment_key_allowlist: Vec<String>,
    pub credential_references: Vec<String>,
    pub policies: CanonicalLaunchPolicyInputs,
    pub model: ah_local_db::LaunchModelSelection,
    pub provider_account_reference: Option<String>,
    pub import_mode: AhrImportMode,
    pub context_policy: String,
    pub workspace_provider: String,
    pub runtime_payload: RuntimePayloadClassification,
    pub activation_payloads: Vec<ActivationPayloadIdentity>,
    pub native_identities: NativeSessionIdentities,
}

/// The branch (ownership root) id of the workspace a session's first launch
/// allocates, derived from the session id alone.
///
/// Derivation instead of random minting is the idempotency seam: the
/// obligation is committed naming this id before the workspace exists, the
/// allocator (`ah branch create --branch-id`) is handed the same id, and a
/// retry of the same session can only ever name the same branch, so a repeated
/// start can neither create a second branch nor leave one nothing names. The
/// shape is the one `ah branch create` mints (`branch-<uuid>`), which is
/// embeddable in a substrate name (`[A-Za-z0-9_.-]`).
pub fn workspace_branch_id(session_id: &str) -> String {
    /// A fixed, random namespace for session-derived workspace branch ids.
    const NAMESPACE: uuid::Uuid = uuid::Uuid::from_u128(0x7d1c_2e9a_55b3_4f0e_8a6c_31d4_b9e0_a2c7);
    format!(
        "branch-{}",
        uuid::Uuid::new_v5(&NAMESPACE, session_id.as_bytes())
    )
}

/// Whether `capsule` was committed before its workspace existed and so still
/// has to be replaced by the final capsule
/// (`SessionObligationStore::bind_launch_capsule`).
pub fn capsule_is_provisional(capsule: &ah_local_db::RedactedLaunchCapsule) -> bool {
    capsule.policy_settings.get(WORKSPACE_BINDING_SETTING).map(String::as_str)
        == Some(WORKSPACE_PROVISIONAL)
}

impl CanonicalLaunchIntent {
    /// Name the workspace branch this launch allocates, and whether the
    /// working directory already is that workspace (`bound`) or only the
    /// directory it is derived from (`provisional`). The branch id is also the
    /// ownership root, so it is the obligation's owner identity.
    pub fn with_workspace_branch(mut self, branch_id: &str, binding: &str) -> Self {
        self.branch_id = Some(branch_id.to_string());
        self.owner_id = Some(branch_id.to_string());
        self.policy_settings
            .insert(WORKSPACE_BRANCH_SETTING.to_string(), branch_id.to_string());
        self.policy_settings
            .insert(WORKSPACE_BINDING_SETTING.to_string(), binding.to_string());
        self
    }

    /// [`Self::build`] that keeps the identity of an obligation already
    /// admitted for this session, so the final capsule of a launch that
    /// admitted a provisional one derives the same obligation and start-effect
    /// root rather than a second obligation.
    pub fn build_for_existing(
        self,
        obligation_id: &str,
        start_effect_root_id: &str,
    ) -> Result<NewSessionObligation> {
        let mut admission = self.build()?;
        admission.obligation_id = obligation_id.to_string();
        admission.start_effect_root_id = start_effect_root_id.to_string();
        Ok(admission)
    }

    /// Deterministically build the durable admission without consulting mutable
    /// runtime state. The resulting IDs are stable across retries of the same
    /// request and change if any launch-relevant field changes.
    pub fn build(self) -> Result<NewSessionObligation> {
        let revision = digest_value(
            "agent-harbor/session-supervision/launch-capsule/v1",
            &serde_json::to_value(&self).context("serialize canonical launch intent")?,
        );
        let sandbox_policy_digest = digest_value("sandbox-policy/v1", &self.policies.sandbox);
        let approval_policy_digest = digest_value("approval-policy/v1", &self.policies.approval);
        let tool_policy_digest = digest_value("tool-policy/v1", &self.policies.tools);
        let network_policy_digest = digest_value("network-policy/v1", &self.policies.network);
        let filesystem_policy_digest =
            digest_value("filesystem-policy/v1", &self.policies.filesystem);
        let secret_policy_digest = digest_value("secret-policy/v1", &self.policies.secrets);
        let resource_policy_digest = digest_value("resource-policy/v1", &self.policies.resources);
        let runtime_identity = digest_value(
            "agent-harbor/session-supervision/runtime-payload-set/v1",
            &serde_json::json!({
                "classification": &self.runtime_payload,
                "activationPayloads": &self.activation_payloads,
            }),
        );
        let identity_seed = Value::Array(vec![
            Value::String(self.session_id.clone()),
            Value::String(revision.clone()),
        ]);
        let identity_digest = digest_value(
            "agent-harbor/session-supervision/obligation-identity/v1",
            &identity_seed,
        );
        let short_identity = identity_digest
            .strip_prefix("sha256:")
            .expect("digest_value always returns a sha256 reference");
        let state = SessionObligationState::new(
            self.session_id.clone(),
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        )
        .context("construct initial managed obligation state")?;

        Ok(NewSessionObligation {
            obligation_id: format!("obligation-{}", &short_identity[..32]),
            session_id: self.session_id,
            task_id: self.task_id,
            branch_id: self.branch_id,
            owner_id: self.owner_id,
            launch_surface_id: self.launch_surface_id,
            state,
            profile_generation: 0,
            agent_software: self.agent_software,
            integration_kind: self.integration_kind,
            agent_version_constraint: self.agent_version_constraint,
            capability_revision: self.capability_revision,
            native_identities: self.native_identities,
            launch_capsule: RedactedLaunchCapsule {
                revision,
                executable_identity: self.executable_identity,
                runtime_identity,
                working_directory: self.working_directory,
                arguments: self.arguments,
                policy_settings: self.policy_settings,
                environment_key_allowlist: self.environment_key_allowlist,
                credential_references: self.credential_references,
                sandbox_policy_digest,
                approval_policy_digest,
                tool_policy_digest,
                network_policy_digest,
                filesystem_policy_digest,
                secret_policy_digest,
                resource_policy_digest,
                model: self.model,
                provider_account_reference: self.provider_account_reference,
                import_mode: self.import_mode,
                context_policy: self.context_policy,
                workspace_provider: self.workspace_provider,
                runtime_payload: self.runtime_payload,
                activation_payloads: self.activation_payloads,
            },
            start_effect_root_id: format!("start-{}", &short_identity[..32]),
            prerequisite: None,
            last_event_id: None,
        })
    }
}

fn digest_value(domain: &str, value: &Value) -> String {
    let mut canonical = String::new();
    write_canonical_json(value, &mut canonical);
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    hasher.update(canonical.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}

fn write_canonical_json(value: &Value, output: &mut String) {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        Value::Number(value) => output.push_str(&value.to_string()),
        Value::String(value) => {
            output
                .push_str(&serde_json::to_string(value).expect("string serialization cannot fail"));
        }
        Value::Array(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                write_canonical_json(value, output);
            }
            output.push(']');
        }
        Value::Object(values) => {
            output.push('{');
            let mut entries: Vec<_> = values.iter().collect();
            entries.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                output.push_str(
                    &serde_json::to_string(key).expect("object-key serialization cannot fail"),
                );
                output.push(':');
                write_canonical_json(value, output);
            }
            output.push('}');
        }
    }
}
