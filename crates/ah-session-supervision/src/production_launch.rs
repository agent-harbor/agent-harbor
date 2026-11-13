// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Secret-free projection and identity helpers shared by every production
//! launch adapter (`specs/Agent-Session-Supervision.md` SS-1 and section 3.1).
//!
//! An adapter collects the final launch values, projects them with the
//! functions here so nothing secret can reach the durable capsule, admits them
//! through [`crate::ManagedLaunchCoordinator::admit_local_launch`], and
//! publishes the spawned process identity built by [`local_process_identity`].
//! Keeping the projection here, beside the coordinator, is what stops each
//! adapter from inventing its own redaction.

use std::collections::BTreeSet;

use ah_domain_types::AgentSoftware;
use ah_recovery_capability::{Backend, registry};
use anyhow::Result;
use sha2::{Digest, Sha256};

pub use ah_local_db::redact_launch_arguments;

/// Names of the environment variables a launch hands its process, as the
/// capsule's `environment_key_allowlist`: sorted, de-duplicated, values never
/// read. A name that is not a canonical environment-variable name (empty, or
/// containing `=`, whitespace or punctuation) cannot be a real variable of a
/// POSIX launch and is omitted rather than stored, because the store accepts
/// only canonical names and a launch must not be refused over an unusable key.
pub fn environment_key_allowlist<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let canonical = |name: &str| {
        let mut characters = name.chars();
        characters
            .next()
            .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
            && characters.all(|c| c == '_' || c.is_ascii_alphanumeric())
    };
    names
        .into_iter()
        .filter(|name| canonical(name))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The stand-in a capsule records for a task prompt: its SHA-256. A prompt is
/// user content of unbounded size that may itself contain secrets, so it is
/// never persisted in the launch capsule; recovery reads the recorded prompt
/// snapshot, not the launch argv.
pub fn prompt_placeholder(prompt: &str) -> String {
    format!("prompt:sha256:{:x}", Sha256::digest(prompt.as_bytes()))
}

/// The recovery-capability revision a launch records for `software` through
/// `backend`: the registry entry's [`revision_id`]. Classification is not
/// probing: a launch of an agent whose entry is not `Supported` is still
/// admitted (its recovery is then blocked visibly), but a pair the registry
/// has no entry for is a refusal, never a default.
///
/// [`revision_id`]: ah_recovery_capability::RecoveryCapability::revision_id
pub fn capability_revision(software: AgentSoftware, backend: Backend) -> Result<String> {
    Ok(registry()
        .classification(software, backend)
        .map_err(|refusal| anyhow::anyhow!("no recovery capability classification: {refusal:?}"))?
        .revision_id())
}

/// Executor identity of the machine-local executor: where a local launch's
/// process lives. Hosted executors name themselves; a local one is the host.
pub fn local_executor_id() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    format!("local:{host}")
}

/// The daemon-boot identity of this process: random per process start, so a
/// supervisor can tell executions launched by an earlier daemon incarnation.
pub fn daemon_boot_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| format!("daemon-boot:{}", uuid::Uuid::new_v4().simple()))
}

/// Build the stable identity of a local Unix process this executor started as
/// the leader of its own process group (`process_group(0)`), for publication
/// through the launch fence.
///
/// A PID alone is never authoritative, so the identity carries the kernel's
/// process start time (`/proc/<pid>/stat` field 22, clock ticks since boot)
/// together with the host boot id. A zombie root still has a readable start
/// time and is accepted: it is a real, unreaped process this executor owns.
/// The process group id equals the PID because the executor created the group
/// for exactly this root. Only Linux publishes today: it is the one platform
/// with both a boot id and a start-time read in this tree, and macOS and
/// Windows containment identities belong to M4m and M4w.
#[cfg(target_os = "linux")]
pub fn local_process_identity(
    allocation: &ah_local_db::AllocatedStart,
    pid: u32,
    runner_manifest_id: &str,
) -> Result<ah_local_db::ExecutionIdentity> {
    // Imported here: only this Linux-only function uses it, so a file-level
    // import is unused (and denied) on macOS and Windows.
    use anyhow::Context as _;
    let signed = i32::try_from(pid).context("process id does not fit a pid_t")?;
    let stat = ah_proc_contain::walk::read_stat(signed)
        .with_context(|| format!("cannot read the start time of launched process {pid}"))?;
    let host_boot_id = ah_background_proc::current_boot_id()
        .context("the host boot id is unreadable, so no process identity can be anchored")?;
    Ok(ah_local_db::ExecutionIdentity {
        execution_id: allocation.execution_id.clone(),
        runner_manifest_id: runner_manifest_id.to_string(),
        native_execution_id: None,
        process_id: Some(i64::from(pid)),
        process_birth_identity: Some(format!("linux-starttime:{}", stat.start)),
        unix_process_group_id: Some(i64::from(pid)),
        unix_cgroup_id: None,
        vm_id: allocation.vm_id.clone(),
        container_id: allocation.container_id.clone(),
        windows_creation_time: None,
        windows_job_object_id: None,
        executor_id: allocation.executor_id.clone(),
        daemon_boot_id: daemon_boot_id().to_string(),
        host_boot_id,
        execution_started_at: chrono::Utc::now()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_supervision_environment_keys_are_names_only() {
        let keys = environment_key_allowlist([
            "ZED",
            "ANTHROPIC_API_KEY",
            "ZED",
            "bad=name",
            "",
            "9lead",
            "_ok",
            "has space",
        ]);
        assert_eq!(keys, ["ANTHROPIC_API_KEY", "ZED", "_ok"]);
    }

    #[test]
    fn test_session_supervision_prompt_placeholder_is_a_digest() {
        let placeholder = prompt_placeholder("my password is hunter2");
        assert!(placeholder.starts_with("prompt:sha256:"));
        assert!(!placeholder.contains("hunter2"));
        assert_eq!(placeholder, prompt_placeholder("my password is hunter2"));
        assert_ne!(placeholder, prompt_placeholder("another"));
    }

    #[test]
    fn test_session_supervision_capability_revision_names_classified_entry() {
        let revision = capability_revision(AgentSoftware::Claude, Backend::NativeCli)
            .expect("claude has a native CLI classification");
        assert!(revision.contains('#'));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_session_supervision_process_identity_is_anchored_to_boot() {
        let allocation = ah_local_db::AllocatedStart {
            execution_id: "execution:test".into(),
            executor_id: "executor:test".into(),
            vm_id: None,
            container_id: None,
        };
        let identity = local_process_identity(&allocation, std::process::id(), "manifest:test")
            .expect("identity of the running test process");
        assert_eq!(identity.process_id, Some(i64::from(std::process::id())));
        assert!(identity.process_birth_identity.unwrap().starts_with("linux-starttime:"));
        assert!(!identity.host_boot_id.is_empty());
        let missing = local_process_identity(&allocation, i32::MAX as u32, "manifest:test");
        assert!(
            missing.is_err(),
            "a process that does not exist has no identity"
        );
    }
}
