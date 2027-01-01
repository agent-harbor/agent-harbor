// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production implementation of the operations a session subset is
//! composed of (WA3b, `specs/Workspace-Repositories.md` § "Preparing a
//! session subset", step 2).
//!
//! [`AhSubsetOperations`] runs `ah` with the command lines
//! `ah_core::branch_ops` builds, the one builder every launcher composes:
//! `ah snapshot create` captures a baseline, `ah branch create
//! --from-snapshot` makes an instance, `ah branch exec` runs the finishing
//! helper inside it, and `ah branch delete` / `ah snapshot delete` remove
//! them. It selects no provider of its own: `ah` captures with the provider
//! the shared selection picks for the baseline's root, honouring the
//! deployment's `fs-snapshots` setting, and branches with the provider that
//! captured the snapshot. It compiles on every platform.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_core::branch_ops::{
    BranchCreate, BranchDelete, BranchExec, BranchList, SnapshotCreate, SnapshotDelete,
    SnapshotList, WINDOWS_INTERPOSE_UNAVAILABLE, sandbox_arg,
};
use ah_domain_types::fs_snapshots::SnapshotProviderKind;
use ah_process_output::ReliableOutput;
use ah_session_subset::{
    Capture, CreatedBranch, FinishSubsetReport, FinishTarget, SessionSubsetError, SubsetOperations,
};

/// The hidden helper that finishes a subset inside its branch
/// (`ah agent workspace finish-subset --plan <file> [--root <dir>]`).
pub const FINISH_SUBSET_ARGS: [&str; 3] = ["agent", "workspace", "finish-subset"];

/// [`SubsetOperations`] through the `ah` executable.
#[derive(Clone, Debug)]
pub struct AhSubsetOperations {
    ah: PathBuf,
    fs_snapshots: Option<String>,
    env: Vec<(OsString, OsString)>,
    env_removed: Vec<OsString>,
    windows: bool,
    for_launch: bool,
}

impl AhSubsetOperations {
    /// Operations run with the `ah` executable at `ah`, capturing with the
    /// shared selection's provider (`auto`, or the `fs-snapshots` key `ah`
    /// reads).
    pub fn new(ah: impl Into<PathBuf>) -> Self {
        Self {
            ah: ah.into(),
            fs_snapshots: None,
            env: Vec::new(),
            env_removed: Vec::new(),
            windows: cfg!(windows),
            for_launch: false,
        }
    }

    /// Capture with the deployment's `fs-snapshots` setting (`zfs`,
    /// `agentharborfs-interpose`, ...) instead of `auto`.
    pub fn with_fs_snapshots(mut self, fs_snapshots: Option<String>) -> Self {
        self.fs_snapshots = fs_snapshots;
        self
    }

    /// Run every `ah` with `name=value` in its environment as well (a test's
    /// snapshots daemon socket, a state directory).
    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// Run every `ah` without `name` in its environment (a caller's own
    /// branch context must not reach the operations).
    pub fn without_env(mut self, name: impl Into<OsString>) -> Self {
        self.env_removed.push(name.into());
        self
    }

    /// The same operations as if on Windows (`true`) or elsewhere: the
    /// Windows interpose fallback is decided by the platform, which a test
    /// on another host passes as a parameter.
    pub fn for_windows(mut self, windows: bool) -> Self {
        self.windows = windows;
        self
    }

    /// Make branches that a session's agent works in without being bound to
    /// them: one that only bound programs see is refused
    /// (`ah_core::branch_ops::FOR_LAUNCH_OPTION`).
    pub fn for_launch(mut self) -> Self {
        self.for_launch = true;
        self
    }

    /// The `ah` command for `args`. `ah` materializes branches and runs a
    /// session's exec operations, i.e. the repository's own code (its Git
    /// hooks, the finishing helper), so it inherits none of the server's
    /// secrets (`server_secrets::scrub_std`, before the caller's own
    /// settings, which win). Everything else of the server's environment
    /// passes through: `ah` needs `PATH`, `HOME` and its configuration (the
    /// `fs-snapshots` key it reads) as any command does, and the names a
    /// caller sets with [`Self::with_env`] (a snapshots daemon socket, a state
    /// directory) are applied after the scrub.
    fn command(&self, args: Vec<OsString>) -> Command {
        let mut command = Command::new(&self.ah);
        // The child runs repository code (Git hooks, the finishing helper):
        // only the allow-listed environment, then the scrub as before.
        ah_core::server_secrets::allow_list_std(&mut command);
        ah_core::server_secrets::scrub_std(&mut command);
        command.args(args);
        for name in &self.env_removed {
            command.env_remove(name);
        }
        for (name, value) in &self.env {
            command.env(name, value);
        }
        command
    }

    /// Run `ah <args>`, returning its output whatever its exit status, or
    /// the failure to start it.
    fn output(&self, operation: &str, args: Vec<OsString>) -> Result<Output, SessionSubsetError> {
        self.command(args).reliable_output().map_err(|error| {
            SessionSubsetError::Provider(format!(
                "cannot run `{} {operation}`: {error}",
                self.ah.display()
            ))
        })
    }

    /// Run `ah <args>` and require success.
    fn run(&self, operation: &str, args: Vec<OsString>) -> Result<Output, SessionSubsetError> {
        let output = self.output(operation, args)?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(SessionSubsetError::Provider(format!(
                "`ah {operation}` exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }

    fn windows_interpose(&self) -> bool {
        self.windows && self.fs_snapshots.as_deref() == Some("agentharborfs-interpose")
    }
}

/// What the providers probed for `root` said, for a fallback reason (Q6).
fn probed_notes(root: &Path) -> String {
    match ah_fs_snapshots::probe_all_providers(root) {
        Ok(probed) => {
            let entries: Vec<String> = probed
                .iter()
                .map(|caps| {
                    let kind = format!("{:?}", caps.kind).to_lowercase();
                    if caps.notes.is_empty() {
                        format!("{kind} (score {})", caps.score)
                    } else {
                        format!("{kind} (score {}: {})", caps.score, caps.notes.join("; "))
                    }
                })
                .collect();
            format!("probed providers: {}", entries.join(", "))
        }
        Err(error) => format!("the providers could not be probed: {error}"),
    }
}

/// The provider kind a branch or snapshot reports, by its name.
fn provider_kind(name: &str) -> Option<SnapshotProviderKind> {
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "zfs" => Some(SnapshotProviderKind::Zfs),
        "btrfs" => Some(SnapshotProviderKind::Btrfs),
        "git" => Some(SnapshotProviderKind::Git),
        _ if name.starts_with("agentharborfs") => Some(SnapshotProviderKind::AgentHarborFs),
        _ => None,
    }
}

/// The helper's report: the last line of its standard output that parses
/// (anything a launcher prints before `CMD` runs is not the report).
fn parse_report(stdout: &[u8]) -> Result<FinishSubsetReport, SessionSubsetError> {
    let text = String::from_utf8_lossy(stdout);
    text.lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .find_map(|line| serde_json::from_str::<FinishSubsetReport>(line.trim()).ok())
        .ok_or_else(|| {
            SessionSubsetError::Verification(format!(
                "the finishing helper printed no report: {:?}",
                text.trim()
            ))
        })
}

impl SubsetOperations for AhSubsetOperations {
    fn capture(&self, name: &str, root: &Path) -> Capture {
        if self.windows_interpose() {
            return Capture::NoCopyOnWrite {
                reason: WINDOWS_INTERPOSE_UNAVAILABLE.to_string(),
            };
        }
        let create = SnapshotCreate {
            workspace_path: root.to_path_buf(),
            fs_snapshots: self.fs_snapshots.clone(),
            name: Some(name.to_string()),
        };
        let output = match self.run("snapshot create", create.args()) {
            Ok(output) => output,
            Err(error) => {
                return Capture::NoCopyOnWrite {
                    reason: format!("{error}; {}", probed_notes(root)),
                };
            }
        };
        let created = match create.parse_output(&output.stdout) {
            Ok(created) => created,
            Err(error) => {
                return Capture::NoCopyOnWrite {
                    reason: format!("{error}; {}", probed_notes(root)),
                };
            }
        };
        match created.provider.as_deref().and_then(provider_kind) {
            Some(SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs)
            | Some(SnapshotProviderKind::AgentHarborFs) => Capture::Snapshot {
                snapshot_id: created.id,
                provider: created.provider.unwrap_or_default().to_ascii_lowercase(),
                native: created.snapshot_id,
            },
            _ => {
                // Only Git (or nothing known) captured it: no copy-on-write
                // provider serves the root. The record is released; the
                // baseline is recorded without an image.
                let released = self.delete_snapshot(&created.id);
                Capture::NoCopyOnWrite {
                    reason: format!(
                        "no copy-on-write provider serves {} (`ah snapshot create` captured it \
                         with {}){}; {}",
                        root.display(),
                        created.provider.as_deref().unwrap_or("no provider"),
                        match released {
                            Ok(()) => String::new(),
                            Err(error) => format!(", and its release failed: {error}"),
                        },
                        probed_notes(root)
                    ),
                }
            }
        }
    }

    fn snapshot_held(&self, snapshot_id: &str) -> Result<bool, SessionSubsetError> {
        let output = self.run("snapshot list", SnapshotList.args())?;
        let listed = SnapshotList
            .parse_output(&output.stdout)
            .map_err(|error| SessionSubsetError::Provider(error.to_string()))?;
        Ok(listed.iter().any(|snapshot| snapshot.id == snapshot_id))
    }

    fn create_branch(
        &self,
        name: &str,
        snapshot_id: &str,
        cwd: &Path,
    ) -> Result<CreatedBranch, SessionSubsetError> {
        let create = BranchCreate {
            name: Some(name.to_string()),
            working_copy: Some("cow-overlay".to_string()),
            cwd: Some(cwd.to_path_buf()),
            from_snapshot: Some(snapshot_id.to_string()),
            ..BranchCreate::default()
        };
        let mut args = create.args();
        // Whether the session has a sandbox is not known here, so its branch
        // is asked for as a sandboxed session's.
        args.extend(sandbox_arg(true).map(OsString::from));
        let mut command = self.command(args);
        if self.for_launch {
            command.arg(ah_core::branch_ops::FOR_LAUNCH_OPTION);
        }
        for (variable, value) in create.env() {
            command.env(variable, value);
        }
        let output = command.reliable_output().map_err(|error| {
            SessionSubsetError::Provider(format!(
                "cannot run `{} branch create`: {error}",
                self.ah.display()
            ))
        })?;
        if !output.status.success() {
            return Err(SessionSubsetError::Provider(format!(
                "`ah branch create --from-snapshot {snapshot_id}` exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let prepared = create
            .parse_output(&output.stdout)
            .map_err(|error| SessionSubsetError::Provider(error.to_string()))?;
        for skipped in &prepared.skipped_hooks {
            tracing::warn!("{skipped}");
        }
        let branch_id = prepared.branch_id.ok_or_else(|| {
            SessionSubsetError::Provider(format!(
                "`ah branch create --from-snapshot {snapshot_id}` reported no branch id"
            ))
        })?;
        Ok(CreatedBranch {
            branch_id,
            exec_path: prepared.exec_path,
            provider: prepared.provider.to_ascii_lowercase(),
            interpose_endpoint: prepared.interpose.map(|binding| binding.endpoint),
        })
    }

    fn finish(
        &self,
        target: FinishTarget<'_>,
        plan: &Path,
    ) -> Result<FinishSubsetReport, SessionSubsetError> {
        let mut helper: Vec<OsString> = vec![self.ah.clone().into()];
        helper.extend(FINISH_SUBSET_ARGS.map(OsString::from));
        helper.extend(["--plan".into(), plan.as_os_str().to_owned()]);
        let (operation, args) = match target {
            FinishTarget::Branch(branch) => (
                format!("branch exec {branch} -- … finish-subset"),
                BranchExec {
                    branch: branch.to_string(),
                    command: helper,
                }
                .args(),
            ),
            FinishTarget::Directory(root) => {
                helper.extend(["--root".into(), root.as_os_str().to_owned()]);
                // The helper is `ah` itself: drop the executable from argv.
                ("finish-subset".to_string(), helper.split_off(1))
            }
        };
        let output = self.output(&operation, args)?;
        if !output.status.success() {
            return Err(SessionSubsetError::Verification(format!(
                "`ah {operation}` exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        parse_report(&output.stdout)
    }

    fn delete_branch(&self, handle: &str) -> Result<(), SessionSubsetError> {
        let output = self.run("branch list", BranchList.args())?;
        let listed = BranchList
            .parse_output(&output.stdout)
            .map_err(|error| SessionSubsetError::Provider(error.to_string()))?;
        let live = listed
            .iter()
            .any(|branch| branch.branch_id == handle || branch.name.as_deref() == Some(handle));
        if !live {
            return Ok(());
        }
        self.run(
            &format!("branch delete {handle}"),
            BranchDelete {
                branch: handle.to_string(),
            }
            .args(),
        )
        .map(drop)
    }

    fn delete_snapshot(&self, snapshot_id: &str) -> Result<(), SessionSubsetError> {
        if !self.snapshot_held(snapshot_id)? {
            return Ok(());
        }
        self.run(
            &format!("snapshot delete {snapshot_id}"),
            SnapshotDelete {
                id: snapshot_id.to_string(),
            }
            .args(),
        )
        .map(drop)
    }

    fn hosted_private_paths(&self, baseline_root: &Path, branch: &CreatedBranch) -> Vec<PathBuf> {
        match provider_kind(&branch.provider) {
            Some(kind) => ah_fs_snapshots::hosted_private_paths(
                &kind,
                baseline_root,
                &branch.exec_path,
                branch.interpose_endpoint.as_deref(),
            ),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WA3b A6/Q6: on Windows, a deployment that names interpose takes the
    /// fallback with the approved reason, before `ah` is run at all (the
    /// executable here does not exist).
    #[test]
    fn wa3b_windows_interpose_subset_takes_the_fallback() {
        let ops = AhSubsetOperations::new("/nonexistent/ah")
            .with_fs_snapshots(Some("agentharborfs-interpose".into()))
            .for_windows(true);
        assert_eq!(
            ops.capture("baseline-b", Path::new("/w")),
            Capture::NoCopyOnWrite {
                reason: WINDOWS_INTERPOSE_UNAVAILABLE.to_string()
            }
        );
        // Elsewhere the same setting tries the capture (and, with no `ah`,
        // falls back naming why).
        let elsewhere = AhSubsetOperations::new("/nonexistent/ah")
            .with_fs_snapshots(Some("agentharborfs-interpose".into()))
            .for_windows(false);
        match elsewhere.capture("baseline-b", Path::new("/w")) {
            Capture::NoCopyOnWrite { reason } => {
                assert!(reason.contains("cannot run"), "{reason}");
                assert!(!reason.contains(WINDOWS_INTERPOSE_UNAVAILABLE), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// A subset does not know whether its session has a sandbox, so its branch
    /// is asked for as a sandboxed session's (`specs/Configuration.md`
    /// § "[branch] Section"). The stand-in for `ah` records its arguments.
    #[cfg(unix)]
    #[test]
    fn a_subsets_branch_is_asked_for_as_a_sandboxed_sessions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("directory");
        let (ah, said) = (dir.path().join("ah"), dir.path().join("args"));
        let answer = r#"{"exec_path":"/w","working_copy":"cow-overlay","provider":"btrfs","cleanup_token":null,"branch_id":"b-1"}"#;
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho '{answer}'\n",
            said.display()
        );
        std::fs::write(&ah, script).expect("write the stand-in");
        std::fs::set_permissions(&ah, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let ops = AhSubsetOperations::new(&ah);
        let created = ops.create_branch("name", "snapshot", dir.path()).expect("created");
        assert_eq!(created.branch_id, "b-1");
        let said = std::fs::read_to_string(said).expect("the arguments");
        assert!(
            said.lines().any(|arg| arg == ah_core::branch_ops::FOR_SANDBOX_OPTION),
            "asked without a sandbox: {said}"
        );
    }

    /// `ah branch create` is told of a launch exactly when the operations are
    /// a session's. The stand-in answers with its arguments and fails.
    #[cfg(unix)]
    #[test]
    fn a_sessions_branch_is_asked_for_as_a_launchs() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let ah = dir.path().join("ah");
        std::fs::write(&ah, "#!/bin/sh\necho \"$@\" >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&ah, std::fs::Permissions::from_mode(0o755)).unwrap();
        let asked = |ops: AhSubsetOperations| {
            ops.create_branch("b", "sp-1", dir.path())
                .expect_err("the stand-in fails")
                .to_string()
        };
        let launch = ah_core::branch_ops::FOR_LAUNCH_OPTION;
        let session = asked(AhSubsetOperations::new(&ah).for_launch());
        assert!(session.contains(launch), "a session's branch: {session}");
        let other = asked(AhSubsetOperations::new(&ah));
        assert!(
            other.contains("--from-snapshot sp-1") && !other.contains(launch),
            "any other branch: {other}"
        );
    }

    /// The `ah` a session subset runs inherits none of the server's secrets
    /// (security, 2026-12-02): it runs the repository's own code. The built
    /// command removes every listed name, and a real `env` started through it
    /// sees none of the server's secrets planted in this process (the vault
    /// passphrase, and the variables that point at the hub's key material),
    /// while a name the caller sets with `with_env` still reaches it. Revert
    /// check: without the scrub both fail.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_ah_a_subset_runs_inherits_no_server_secret() {
        const PLANTED: &[(&str, &str)] = &[
            ("AH_VAULT_PASSPHRASE", "planted-server-secret-7d41"),
            ("AH_API_KEY_FILE", "/planted/api-key-7d41"),
            ("AH_API_KEYS_DIR", "/planted/api-keys-7d41"),
            ("CREDENTIALS_DIRECTORY", "/planted/credentials-7d41"),
        ];
        let previous: Vec<_> = PLANTED
            .iter()
            .map(|(name, _)| (*name, ah_proc_contain::server_secrets::var_os(name)))
            .collect();
        for (name, value) in PLANTED {
            // SAFETY: `serial(env)`; restored below.
            unsafe { std::env::set_var(name, value) };
        }
        let ops = AhSubsetOperations::new("env").with_env("AH_SUBSET_EXPLICIT", "kept");
        let command = ops.command(Vec::new());
        let scrubbed = ah_core::server_secrets::command_is_scrubbed(&command);
        let output = ops.command(Vec::new()).reliable_output();
        for (name, value) in previous {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        assert!(scrubbed, "the built command removes every server secret");
        let output = output.expect("run env through the subset's command");
        let environment = String::from_utf8_lossy(&output.stdout);
        for (name, value) in PLANTED {
            assert!(
                !environment.lines().any(|line| line.starts_with(&format!("{name}="))),
                "the child sees the server's {name}: {environment}"
            );
            assert!(
                !environment.contains(value),
                "the child sees {name}'s value"
            );
        }
        assert!(
            environment.lines().any(|line| line == "AH_SUBSET_EXPLICIT=kept"),
            "the caller's own setting reaches the child: {environment}"
        );
    }

    /// The `ah` a subset runs gets only the allow-listed environment
    /// (`server_secrets::allow_list_std`; the follow-up to the 2026-12-02
    /// security issue): a real `env` started through the command sees an
    /// ordinary `AH_*` setting and `PATH`, but not a host variable outside
    /// the list, nor an `AH_*` name that only looks like a secret's (one no
    /// list names yet). Revert check: without the allow-list it fails.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_ah_a_subset_runs_gets_only_the_allow_listed_environment() {
        const PLANTED: &[(&str, &str)] = &[
            ("AH_FUTURE_SECRET_TOKEN", "planted-future-token-5c2e"),
            ("AH_SIGNING_PRIVATE_PEM", "planted-private-pem-5c2e"),
            ("HUB_HOST_ONLY_SETTING", "planted-host-setting-5c2e"),
            ("AH_SUBSET_PLAIN_SETTING", "plain-5c2e"),
        ];
        let previous: Vec<_> = PLANTED
            .iter()
            .map(|(name, _)| (*name, ah_proc_contain::server_secrets::var_os(name)))
            .collect();
        for (name, value) in PLANTED {
            // SAFETY: `serial(env)`; restored below.
            unsafe { std::env::set_var(name, value) };
        }
        let output = AhSubsetOperations::new("env")
            .with_env("AH_SUBSET_EXPLICIT", "kept")
            .command(Vec::new())
            .reliable_output();
        for (name, value) in previous {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        let output = output.expect("run env through the subset's command");
        let environment = String::from_utf8_lossy(&output.stdout);
        let has =
            |name: &str| environment.lines().any(|line| line.starts_with(&format!("{name}=")));
        for name in [
            "AH_FUTURE_SECRET_TOKEN",
            "AH_SIGNING_PRIVATE_PEM",
            "HUB_HOST_ONLY_SETTING",
        ] {
            assert!(
                !has(name),
                "the child gets only the allow-listed environment, not {name}: {environment}"
            );
        }
        assert!(has("PATH"), "PATH reaches the child: {environment}");
        assert!(
            environment.lines().any(|line| line == "AH_SUBSET_PLAIN_SETTING=plain-5c2e"),
            "an ordinary AH_* setting reaches the child: {environment}"
        );
        assert!(
            environment.lines().any(|line| line == "AH_SUBSET_EXPLICIT=kept"),
            "the caller's own setting reaches the child: {environment}"
        );
    }

    #[test]
    fn the_report_is_the_last_json_line() {
        let report = parse_report(
            b"noise\n{\"branch_path\":\"/w\",\"parked\":[\"b\"],\"parking_ms\":3}\n\n",
        )
        .unwrap();
        assert_eq!(report.parked, vec!["b".to_string()]);
        assert!(parse_report(b"nothing here").is_err());
        assert_eq!(
            provider_kind("AgentHarborFs"),
            Some(SnapshotProviderKind::AgentHarborFs)
        );
        assert_eq!(provider_kind("none"), None);
    }
}
