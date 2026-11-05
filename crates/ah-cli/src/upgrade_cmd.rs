// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah upgrade` (`specs/Live-Upgrades.md` § CLI).
//!
//! `ah upgrade status` reports which Agent Harbor build each long-lived part
//! of this host runs, against the installed version (§ Display): the daemon,
//! from its PID file, and each running session's runner, from the live
//! reference its recorder keeps in the activation store. It is read-only and
//! never starts a daemon. `apply` and the agent forms follow in LU-M7 once
//! the viewer (LU-M4) and agent (LU-M6) upgrades exist.

use std::path::{Path, PathBuf};

use ah_activation_store::{LiveReference, LiveReferenceKind};
use ah_rest_api_contract::{FilterQuery, Session, SessionStatus};
use ah_server::current_build::{CurrentBuild, CurrentLookup, payload_identity_executable};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::daemon::{
    DaemonPidFile, is_pid_alive, local_rest_base_url_from_pid_endpoint, read_pid_file,
    resolve_active_pid_file_path,
};

#[derive(Args, Debug, Clone)]
pub struct UpgradeArgs {
    #[command(subcommand)]
    pub command: UpgradeCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum UpgradeCommands {
    /// The installed Agent Harbor version, the daemon's build, and each
    /// running session's runner build and agent version.
    Status(UpgradeStatusArgs),
}

#[derive(Args, Debug, Clone)]
pub struct UpgradeStatusArgs {
    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

impl UpgradeArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        match self.command {
            UpgradeCommands::Status(args) => {
                let report = gather_status().await;
                let text = if json || args.json {
                    format!("{}\n", serde_json::to_string_pretty(&report)?)
                } else {
                    render_status(&report)
                };
                // Direct stdout write; this is a user-facing CLI command.
                #[allow(clippy::disallowed_methods)]
                {
                    print!("{text}");
                }
                Ok(())
            }
        }
    }
}

/// How a build compares with the installed version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    /// It lies under the installed version's runtime root.
    Current,
    /// It lies elsewhere.
    Behind,
    /// There is no installed version, or nothing names the build.
    Unknown,
}

impl BuildState {
    fn of(installed: Option<&CurrentBuild>, path: Option<&Path>) -> Self {
        match (installed, path) {
            (Some(installed), Some(path)) if installed.contains(path) => Self::Current,
            (Some(_), Some(_)) => Self::Behind,
            _ => Self::Unknown,
        }
    }

    /// The word printed for this state; `behind` is the word for [`Self::Behind`]
    /// (`behind` for the daemon, `runner behind` for a session, § Display).
    fn label(self, behind: &'static str) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Behind => behind,
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledVersion {
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonBuild {
    pub pid: u32,
    /// The executable the daemon's payload identity names, when it names one.
    pub executable: Option<PathBuf>,
    pub build: BuildState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerBuild {
    pub pid: Option<u32>,
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionBuild {
    pub session_id: String,
    pub agent: String,
    /// The version the recorder reported; `None` when it reported none.
    pub agent_version: Option<String>,
    pub runner: Option<RunnerBuild>,
    pub runner_build: BuildState,
}

/// What `ah upgrade status` reports.
///
/// Each source is read on its own, and one that cannot be read is reported
/// in its `*_unreadable` field instead of failing the command: an operator
/// asking which builds run should still see the ones that could be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpgradeStatus {
    /// `None`: no store governs this daemon.
    pub installed: Option<InstalledVersion>,
    /// Why the governing store's current version could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_unreadable: Option<String>,
    /// `None`: no daemon runs.
    pub daemon: Option<DaemonBuild>,
    pub sessions: Vec<SessionBuild>,
    /// Why the daemon's session list could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions_unreadable: Option<String>,
    /// Why the store's runner references, or some of them, could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runners_unreadable: Option<String>,
}

/// Reads the host's state and composes the report. Only the session list
/// comes from the daemon; everything else is read from files, without
/// writing or locking anything.
async fn gather_status() -> UpgradeStatus {
    let pid_file = resolve_active_pid_file_path();
    let lookup = CurrentBuild::lookup_for_daemon(&pid_file);
    let daemon = read_pid_file(&pid_file).ok().filter(|daemon| is_pid_alive(daemon.pid));
    // With no daemon there are no sessions to place, so the store's runner
    // references are not read either.
    let (sessions, sessions_unreadable, runners, runners_unreadable) = match &daemon {
        Some(daemon) => {
            let (sessions, sessions_unreadable) = match running_sessions(&pid_file, daemon).await {
                Ok(sessions) => (sessions, None),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            };
            let (runners, runners_unreadable) = runner_references();
            (sessions, sessions_unreadable, runners, runners_unreadable)
        }
        None => (Vec::new(), None, Vec::new(), None),
    };
    UpgradeStatus {
        sessions_unreadable,
        runners_unreadable,
        ..compose_status(&lookup, daemon.as_ref(), &sessions, &runners)
    }
}

/// The daemon's `running` sessions, over its local REST endpoint, with the
/// credential the environment gives every REST command
/// (`crate::rest_cli::resolve_auth`).
async fn running_sessions(pid_file: &Path, daemon: &DaemonPidFile) -> Result<Vec<Session>> {
    let rest = daemon.rest.as_ref().with_context(|| {
        format!(
            "the daemon's PID file {} advertises no REST endpoint yet",
            pid_file.display()
        )
    })?;
    let base_url = local_rest_base_url_from_pid_endpoint(pid_file, rest)?;
    let auth = crate::rest_cli::resolve_auth(&crate::rest_cli::RestTargetArgs::default());
    let target = crate::rest_cli::RestTarget::from_base_url(&base_url, auth)?;
    let filters = FilterQuery {
        status: Some(SessionStatus::Running.to_string()),
        // Every running session, not the first page.
        per_page: Some(0),
        ..FilterQuery::default()
    };
    let sessions = target
        .rest_client()
        .list_sessions(Some(&filters))
        .await
        .with_context(|| format!("listing the daemon's sessions at {base_url}"))?
        .items;
    Ok(sessions)
}

/// The runner references in the store the environment names whose process
/// still runs, and why any could not be read.
///
/// The reference files are read directly rather than through
/// [`ah_activation_store::ActivationStore::open`], which creates the store's
/// directories and takes its mutation lock: this command may run where the
/// store is read-only, or while an activation holds the lock, as
/// [`CurrentBuild::read_store`] may. A file that cannot be parsed is named
/// and skipped.
fn runner_references() -> (Vec<LiveReference>, Option<String>) {
    match std::env::var_os(ah_server::current_build::ACTIVATION_STORE_ENV)
        .filter(|value| !value.is_empty())
    {
        Some(store) => runner_references_in(Path::new(&store)),
        None => (Vec::new(), None),
    }
}

/// [`runner_references`] of the store at `store`.
fn runner_references_in(store: &Path) -> (Vec<LiveReference>, Option<String>) {
    let dir = store.join(ah_activation_store::LIVE_REFERENCES);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(error) => return (Vec::new(), Some(format!("{}: {error}", dir.display()))),
    };
    let mut references = Vec::new();
    let mut unreadable = Vec::new();
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                unreadable.push(format!("{}: {error}", dir.display()));
                continue;
            }
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read(&path).map_err(|error| error.to_string()).and_then(|bytes| {
            serde_json::from_slice::<LiveReference>(&bytes).map_err(|error| error.to_string())
        }) {
            Ok(reference) => references.push(reference),
            Err(error) => unreadable.push(format!("{}: {error}", path.display())),
        }
    }
    let references = references
        .into_iter()
        .filter(|reference| reference.kind == LiveReferenceKind::Runner)
        .filter(|reference| !crate::daemon::upgrade::runner_reference_process_gone(reference))
        .collect();
    (
        references,
        (!unreadable.is_empty()).then(|| unreadable.join("; ")),
    )
}

/// The live runner reference for `session_id`. A session has one runner, but
/// a leftover whose process could not be told dead (no recorded start time)
/// may still name it, so the newest reference wins, by its creation time and
/// then by its start time.
fn runner_of<'a>(runners: &'a [LiveReference], session_id: &str) -> Option<&'a LiveReference> {
    runners
        .iter()
        .filter(|reference| {
            reference.metadata.get("session_id").map(String::as_str) == Some(session_id)
        })
        .max_by_key(|reference| {
            (
                reference.created_at_unix_seconds,
                reference
                    .metadata
                    .get(ah_server::session_adoption::RUNNER_PROCESS_START_TICKS)
                    .and_then(|ticks| ticks.parse::<u64>().ok()),
            )
        })
}

/// The report from what [`gather_status`] read.
pub fn compose_status(
    lookup: &CurrentLookup,
    daemon: Option<&DaemonPidFile>,
    sessions: &[Session],
    runners: &[LiveReference],
) -> UpgradeStatus {
    let (installed, installed_unreadable) = match lookup {
        CurrentLookup::Current(build) => (Some(build), None),
        CurrentLookup::None => (None, None),
        CurrentLookup::Unreadable(reason) => (None, Some(reason.clone())),
    };
    let daemon = daemon.map(|daemon| {
        let executable = payload_identity_executable(&daemon.version);
        DaemonBuild {
            pid: daemon.pid,
            build: BuildState::of(installed, executable.as_deref()),
            executable,
        }
    });
    let sessions = sessions
        .iter()
        .filter(|session| session.status == SessionStatus::Running)
        .map(|session| {
            let runner = runner_of(runners, &session.id).map(|reference| RunnerBuild {
                pid: reference.pid,
                root: reference.runtime_root.root.clone(),
            });
            SessionBuild {
                session_id: session.id.clone(),
                agent: session.agent.agent.software.to_string(),
                agent_version: ah_rest_api_contract::reported_agent_detail(
                    &session.agent.agent.version,
                )
                .map(str::to_string),
                runner_build: BuildState::of(
                    installed,
                    runner.as_ref().map(|runner| runner.root.as_path()),
                ),
                runner,
            }
        })
        .collect();
    UpgradeStatus {
        installed: installed.map(|build| InstalledVersion {
            root: build.root().to_path_buf(),
        }),
        installed_unreadable,
        daemon,
        sessions,
        sessions_unreadable: None,
        runners_unreadable: None,
    }
}

/// Tab-separated lines, like `ah session list`: `installed`, `daemon`, one
/// line per running session, then a `sessions` or `runners` line for a
/// source that could not be read.
pub fn render_status(status: &UpgradeStatus) -> String {
    let mut out = String::new();
    match (&status.installed, &status.installed_unreadable) {
        (Some(installed), _) => out.push_str(&format!("installed\t{}\n", installed.root.display())),
        (None, Some(reason)) => out.push_str(&format!("installed\tunreadable ({reason})\n")),
        (None, None) => out.push_str("installed\tnone (no activation store governs this daemon)\n"),
    }
    match &status.daemon {
        Some(daemon) => out.push_str(&format!(
            "daemon\tpid {}\t{}\t{}\n",
            daemon.pid,
            daemon
                .executable
                .as_ref()
                .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
            daemon.build.label("behind"),
        )),
        None => out.push_str("daemon\tnot running\n"),
    }
    for session in &status.sessions {
        let agent = match &session.agent_version {
            Some(version) => format!("{} {version}", session.agent),
            None => session.agent.clone(),
        };
        out.push_str(&format!(
            "{}\t{agent}\t{}\t{}\n",
            session.session_id,
            session.runner.as_ref().map_or_else(
                || "-".to_string(),
                |runner| runner.root.display().to_string()
            ),
            session.runner_build.label("runner behind"),
        ));
    }
    if let Some(reason) = &status.sessions_unreadable {
        out.push_str(&format!("sessions\tunreadable ({reason})\n"));
    }
    if let Some(reason) = &status.runners_unreadable {
        out.push_str(&format!("runners\tunreadable ({reason})\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_cmd::tests::sample_session;

    fn runner_reference(session_id: &str, root: &Path) -> LiveReference {
        let mut reference = LiveReference::immutable_package_root_with_gc_root(
            format!("runner-{session_id}"),
            LiveReferenceKind::Runner,
            Some(4242),
            "package",
            root,
            None,
        );
        reference.metadata.insert("session_id".to_string(), session_id.to_string());
        reference
    }

    fn pid_file(version: &str) -> DaemonPidFile {
        serde_json::from_value(serde_json::json!({
            "pid": 77,
            "version": version,
            "started_at": "2026-11-05T00:00:00Z",
            "control_sock": "/run/ah.sock",
        }))
        .unwrap()
    }

    /// Without an installed version nothing is behind, a session no runner
    /// reference names has no runner build, and only `running` sessions are
    /// listed; the agent version is the reported one, never the `latest`
    /// stand-in.
    #[test]
    #[serial_test::parallel(env)]
    fn sessions_without_an_installed_version_or_a_runner_reference_read_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut reported = sample_session();
        reported.id = "reported".to_string();
        reported.agent.agent.version = "2.1.312".to_string();
        let mut unpinned = sample_session();
        unpinned.id = "unpinned".to_string();
        let mut paused = sample_session();
        paused.id = "paused".to_string();
        paused.status = SessionStatus::Paused;
        let sessions = [reported, unpinned, paused];
        let runners = [runner_reference("reported", &root)];
        let daemon = pid_file(&format!("1.0|bin:{}/bin/ah:1:2:3:4:5", root.display()));

        let status = compose_status(&CurrentLookup::None, Some(&daemon), &sessions, &runners);
        assert_eq!(status.installed, None);
        let daemon = status.daemon.as_ref().unwrap();
        assert_eq!(daemon.build, BuildState::Unknown);
        assert_eq!(daemon.executable, Some(root.join("bin/ah")));
        let ids: Vec<&str> = status.sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, ["reported", "unpinned"]);
        assert_eq!(status.sessions[0].agent_version.as_deref(), Some("2.1.312"));
        assert_eq!(status.sessions[0].runner_build, BuildState::Unknown);
        assert_eq!(status.sessions[1].agent_version, None);
        assert_eq!(status.sessions[1].runner, None);

        let text = render_status(&status);
        assert_eq!(
            text,
            format!(
                "installed\tnone (no activation store governs this daemon)\n\
                 daemon\tpid 77\t{}\tunknown\n\
                 reported\tclaude 2.1.312\t{}\tunknown\n\
                 unpinned\tclaude\t-\tunknown\n",
                root.join("bin/ah").display(),
                root.display()
            )
        );
    }

    /// Against an installed version, a session no runner reference names
    /// still reads `unknown`, not `runner behind`; an identity without an
    /// executable leaves the daemon `unknown`; an unreadable store says why.
    #[test]
    #[serial_test::parallel(env)]
    fn an_installed_version_judges_only_the_builds_something_names() {
        let dir = tempfile::tempdir().unwrap();
        let installed = CurrentBuild::from_root(dir.path()).unwrap();
        let mut unpinned = sample_session();
        unpinned.id = "unpinned".to_string();

        let status = compose_status(
            &CurrentLookup::Current(installed.clone()),
            Some(&pid_file("bare-version")),
            &[unpinned],
            &[],
        );
        assert_eq!(status.installed.as_ref().unwrap().root, installed.root());
        assert_eq!(status.daemon.as_ref().unwrap().build, BuildState::Unknown);
        assert_eq!(status.sessions[0].runner_build, BuildState::Unknown);

        let status = compose_status(
            &CurrentLookup::Unreadable("current.json: bad".to_string()),
            None,
            &[],
            &[],
        );
        assert_eq!(
            render_status(&status),
            "installed\tunreadable (current.json: bad)\ndaemon\tnot running\n"
        );
    }

    /// Against an installed version, a daemon or runner under its root reads
    /// `current` and one elsewhere `behind`, printed `runner behind` for a
    /// session.
    #[test]
    #[serial_test::parallel(env)]
    fn builds_under_the_installed_root_are_current_and_others_behind() {
        let installed_dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let installed = CurrentBuild::from_root(installed_dir.path()).unwrap();
        let other = other_dir.path().canonicalize().unwrap();
        let mut current = sample_session();
        current.id = "current".to_string();
        let mut behind = sample_session();
        behind.id = "behind".to_string();
        let runners = [
            runner_reference("current", installed.root()),
            runner_reference("behind", &other),
        ];
        let daemon = pid_file(&format!(
            "1.0|bin:{}/bin/ah:1:2:3:4:5",
            installed.root().display()
        ));

        let status = compose_status(
            &CurrentLookup::Current(installed.clone()),
            Some(&daemon),
            &[current, behind],
            &runners,
        );
        assert_eq!(status.daemon.as_ref().unwrap().build, BuildState::Current);
        assert_eq!(status.sessions[0].runner_build, BuildState::Current);
        assert_eq!(status.sessions[1].runner_build, BuildState::Behind);
        assert_eq!(
            render_status(&status),
            format!(
                "installed\t{root}\n\
                 daemon\tpid 77\t{root}/bin/ah\tcurrent\n\
                 current\tclaude\t{root}\tcurrent\n\
                 behind\tclaude\t{other}\trunner behind\n",
                root = installed.root().display(),
                other = other.display()
            )
        );

        let daemon = pid_file(&format!("1.0|bin:{}/bin/ah:1:2:3:4:5", other.display()));
        let status = compose_status(&CurrentLookup::Current(installed), Some(&daemon), &[], &[]);
        assert_eq!(status.daemon.unwrap().build, BuildState::Behind);
    }

    /// When two live references name one session, the newer one is the
    /// session's runner, whichever sorts first by reference id (the order the
    /// store lists them in).
    #[test]
    #[serial_test::parallel(env)]
    fn the_newest_of_two_references_to_one_session_is_its_runner() {
        let old_dir = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        let mut older = runner_reference("s", old_dir.path());
        older.reference_id = "runner-s-10234".to_string();
        older.created_at_unix_seconds = 100;
        let mut newer = runner_reference("s", new_dir.path());
        newer.reference_id = "runner-s-9876".to_string();
        newer.created_at_unix_seconds = 200;
        let runners = [older, newer];
        assert_eq!(
            runner_of(&runners, "s").map(|reference| reference.reference_id.as_str()),
            Some("runner-s-9876")
        );
        assert!(runner_of(&runners, "other").is_none());
    }

    /// The store's references are read without opening it: nothing is created
    /// in it, a file that does not parse is named and skipped, a reference of
    /// another kind or to an exited process is left out, and a store without
    /// a reference directory has none.
    #[test]
    #[serial_test::parallel(env)]
    fn runner_references_are_read_without_writing_the_store() {
        let store = tempfile::tempdir().unwrap();
        assert_eq!(runner_references_in(store.path()), (Vec::new(), None));
        assert_eq!(
            std::fs::read_dir(store.path()).unwrap().count(),
            0,
            "reading creates nothing in the store"
        );

        let dir = store.path().join(ah_activation_store::LIVE_REFERENCES);
        std::fs::create_dir(&dir).unwrap();
        let mut live = runner_reference("live", store.path());
        live.pid = Some(std::process::id());
        let mut exited = runner_reference("exited", store.path());
        let mut child = std::process::Command::new("true").spawn().unwrap();
        exited.pid = Some(child.id());
        child.wait().unwrap();
        let mut daemon = runner_reference("daemon", store.path());
        daemon.kind = LiveReferenceKind::Daemon;
        daemon.pid = Some(std::process::id());
        for reference in [&live, &exited, &daemon] {
            std::fs::write(
                dir.join(format!("{}.json", reference.reference_id)),
                serde_json::to_vec(reference).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(dir.join("broken.json"), b"{").unwrap();

        let (references, unreadable) = runner_references_in(store.path());
        assert_eq!(references, vec![live]);
        let unreadable = unreadable.unwrap();
        assert!(unreadable.contains("broken.json"), "{unreadable}");
        assert_eq!(
            std::fs::read_dir(store.path()).unwrap().count(),
            1,
            "reading takes no lock file"
        );
    }

    /// A source that could not be read is printed after the sessions.
    #[test]
    #[serial_test::parallel(env)]
    fn unreadable_sources_are_reported_not_fatal() {
        let status = UpgradeStatus {
            sessions_unreadable: Some("refused".to_string()),
            runners_unreadable: Some("broken.json: eof".to_string()),
            ..compose_status(&CurrentLookup::None, Some(&pid_file("bare")), &[], &[])
        };
        assert_eq!(
            render_status(&status),
            "installed\tnone (no activation store governs this daemon)\n\
             daemon\tpid 77\t-\tunknown\n\
             sessions\tunreadable (refused)\n\
             runners\tunreadable (broken.json: eof)\n"
        );
    }
}
