// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Windows sandbox's hiding of Agent Harbor's sensitive state for an
//! `ah agent start` launch (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 5.3.1, audit SEC-699): the shared hide set, each state root whole, denied
//! to the workload's restricted token by the kernel, with only the paths this
//! launch hands its workload re-allowed. Kept out of `start.rs`, which is at
//! the repository's file-size limit.

use std::path::PathBuf;

use ah_agents::traits::AgentLaunchConfig;
use ah_config_types::sandbox::SandboxConfig;
use ah_sandbox_windows::state_hiding::{self, PreparedHiding};

/// The paths a launch hands its workload read-write, and so re-allows
/// inside a hidden path: its working directory, the agent's home, and the
/// launch's read-write grants (the session's artifact directory among them,
/// `AgentStartArgs::apply_reporting_launch_config`).
pub(crate) fn launch_grants(settings: &SandboxConfig, config: &AgentLaunchConfig) -> Vec<PathBuf> {
    let mut grants = vec![config.working_dir.clone(), config.home_dir.clone()];
    grants.extend(settings.rw_paths.iter().map(PathBuf::from));
    grants
}

/// What every Windows sandboxed launch tells the user
/// (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.3.1, SEC-738).
const UNTRUSTED_CODE_NOTICE: &str = "warning: Windows sandbox: Agent Harbor's state is hidden \
     from the agent's ordinary file and process access, but this sandbox does not isolate \
     untrusted code (code that manipulates its own token can reach it); see SEC-738";

/// Put the hiding in place for a launch of `config` under `settings`, and
/// return the restricted token to create the workload with. The permission
/// changes and the check run on a blocking thread: a first launch walks every
/// hidden directory's contents.
///
/// # Errors
///
/// When the hiding cannot be put in place or is found unenforced: the launch
/// is refused rather than run with the state reachable.
pub(crate) async fn prepare(
    settings: &SandboxConfig,
    config: &AgentLaunchConfig,
) -> anyhow::Result<PreparedHiding> {
    let grants = launch_grants(settings, config);
    let home = config.home_dir.clone();
    // Say what the hiding is and is not (`Local-Sandboxing-on-Windows.md`
    // § 5.3.1, SEC-738): it stops ordinary reads, not code written to escape.
    tracing::warn!(target: "ah::sandbox::windows", "{UNTRUSTED_CODE_NOTICE}");
    // The user's notice, not log noise: the "CLI user interface output"
    // escape hatch of `specs/Logging-Guidelines.md`. `ah agent start` logs to
    // a file, so the log line alone would never reach the user.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!("{UNTRUSTED_CODE_NOTICE}");
    }
    let prepared = tokio::task::spawn_blocking(move || {
        let plan = state_hiding::host_plan(&grants, Some(&home));
        for (root, reason) in &plan.kept_entry_by_entry {
            tracing::warn!(
                target: "ah::sandbox::windows",
                root = %root.display(),
                reason,
                "Windows sandbox: this Agent Harbor state root is hidden entry by entry, not whole"
            );
        }
        for (entry, reason) in &plan.unguarded_overrides {
            tracing::warn!(
                target: "ah::sandbox::windows",
                entry = %entry.display(),
                reason,
                "Windows sandbox: this override's directory cannot refuse new entries, so a \
                 missing entry there is not protected until Agent Harbor creates it"
            );
        }
        state_hiding::prepare(&plan)
    })
    .await
    .map_err(|e| anyhow::anyhow!("the Windows sandbox's state hiding did not finish: {e}"))?;
    prepared.map_err(|e| {
        anyhow::anyhow!(
            "the Windows sandbox could not hide Agent Harbor's sensitive state from the agent: \
             {e}\nRefusing to launch: the agent would be able to read it."
        )
    })
}
